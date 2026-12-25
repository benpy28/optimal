//! The IOMMUs (Phase 1c, step 1c4b): find every remapping unit the
//! firmware tables list, read what it can do and what firmware left on,
//! and work out which PCI functions, I/O APICs and HPETs it covers
//! (`optimal_iommu`).
//!
//! [`init`] only reads registers (step 1c4b1). After `crate::dma` has quietened the
//! devices, [`block`] turns the units on with every device's DMA blocked
//! ([`intel`], [`amd`]), or takes over those firmware left on (1c4b2), and
//! with every interrupt blocked but for those the kernel gave out
//! ([`remap`], 1c4b3).

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    reason = "older than the rule: each is a check that stops the kernel"
)]

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;

use optimal_acpi::dmar::{Dmar, Units};
use optimal_acpi::ivrs::Ivrs;
use optimal_iommu::amdvi::build::Tables;
use optimal_iommu::amdvi::event;
use optimal_iommu::cover::{self, By, Cover, Segment, Source};
use optimal_iommu::mem::{Range, Refused};
use optimal_iommu::storm::Meter;
use optimal_iommu::vtd::fault;
use optimal_iommu::{amdvi, vtd};
use optimal_mm::PAGE_SIZE;

use crate::arch::Mmio;
use crate::bootinfo::{BootInfo, Kind as MemoryKind};
use crate::dma::{Dma, Keep};
use crate::mm::paging;
use crate::sync::{IrqSpinLock, Once, order};

mod amd;
pub mod domains;
mod intel;
mod memory;
mod remap;
pub mod storm;

#[cfg(feature = "ktest")]
mod dirt;
#[cfg(feature = "ktest")]
pub mod edu;
#[cfg(feature = "ktest")]
pub mod hostile;
#[cfg(feature = "ktest")]
mod tests;

pub use remap::{Route, Sender, change_pin, pin_index, route_msi, unroute_msi};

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
pub struct Regs(Mmio);

impl Regs {
    pub fn read32(self, offset: u64) -> u32 {
        self.0.read32(offset)
    }
    pub fn read64(self, offset: u64) -> u64 {
        self.0.read64(offset)
    }
    fn write32(self, offset: u64, value: u32) {
        crate::arch::cpu::mfence();
        // SAFETY: what a write makes the unit do is up to the callers,
        // `intel` and `amd` alone: they only ever point it at tables from
        // `memory`, which are never freed, and block more DMA.
        unsafe { self.0.write32(offset, value) }
    }
    fn write64(self, offset: u64, value: u64) {
        crate::arch::cpu::mfence();
        // SAFETY: as in write32.
        unsafe { self.0.write64(offset, value) }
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
        /// Of its IVHD block.
        flags: u8,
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
pub fn get() -> &'static Iommus {
    IOMMUS.get().expect("IOMMUs read before init")
}

/// After `pci::init` (scopes are matched to the enumerated functions).
pub fn init(info: &BootInfo) -> &'static Iommus {
    #[cfg(feature = "ktest")]
    if let Some(word) = crate::boot::arg(info.cmdline(), "iommudirt") {
        dirt::apply(info, word);
    }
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
                        .map(|u| amdvi_unit(info, u.segment, u.base, u.flags, w))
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
        .map(Regs)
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

fn amdvi_unit(info: &BootInfo, segment: u16, base: u64, flags: u8, w: &mut Vec<String>) -> Unit {
    let read = || {
        let r = map(info, base, amdvi::REGISTER_BYTES)?;
        let (control, features) = (r.read64(amdvi::CONTROL), r.read64(amdvi::EXTENDED_FEATURES));
        if control == u64::MAX && features == u64::MAX {
            return Err("nothing answers there".into());
        }
        let state = State::AmdVi {
            control: amdvi::Control::decode(control),
            features: amdvi::Features::decode(features),
            flags,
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
                ..
            } => write!(
                line,
                "says up to {} levels, x2APIC {} (not relied on); firmware left it {}",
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
        "iommu: {kind}, {} units; cover {covered} of {of} functions, {} of {} I/O APICs, {} HPETs; {} reserved ranges, {} scopes for absent devices; {} warnings",
        i.units.len(),
        i.ioapics.0,
        i.ioapics.1,
        i.cover.hpets.len(),
        i.cover.reserved.len(),
        i.cover.absent,
        i.warnings.len()
    );
}

/// A device that keeps some memory while everything else is blocked.
pub struct Allowed {
    pub source: Source,
    /// Every ID its requests may carry ([`cover::requesters`]).
    pub requesters: Vec<u16>,
    /// Every ID in its group ([`domains::group`]).
    pub group: Vec<u16>,
    pub unit: usize,
    pub ranges: Vec<Range>,
    /// Why it was blocked after all.
    pub refused: Option<Refused>,
}

/// How long a unit gets for anything it is told to do.
const PATIENCE_NS: u64 = 100_000_000;

fn until(mut done: impl FnMut() -> bool) -> bool {
    let end = crate::clock::now_ns() + PATIENCE_NS;
    loop {
        if done() {
            return true;
        }
        if crate::clock::now_ns() > end {
            return false;
        }
        core::hint::spin_loop();
    }
}

enum Live {
    Intel(intel::Live),
    Amd(amd::Live),
}

/// One thing a unit recorded.
#[derive(Clone, Copy, Debug)]
pub enum Fault {
    Intel(fault::Fault),
    Amd(event::Event),
}

#[cfg(feature = "ktest")]
impl Fault {
    /// The requester ID, the address, and whether it was a write, if this
    /// is a device's DMA refused.
    fn dma(&self) -> Option<(u16, u64, bool)> {
        match *self {
            Fault::Intel(f) if !f.interrupt => {
                Some((f.source, f.address, f.access == fault::Access::Write))
            }
            Fault::Amd(event::Event {
                kind:
                    event::Kind::PageFault {
                        write,
                        interrupt: false,
                        ..
                    },
                source: Some(source),
                address,
            }) => Some((source, address, write)),
            _ => None,
        }
    }
}

impl Fault {
    /// The requester ID that caused it, if one did.
    fn source(&self) -> Option<u16> {
        match self {
            Fault::Intel(f) => Some(f.source),
            Fault::Amd(e) => e.source,
        }
    }
}

impl Live {
    /// Block a source for good, and record no more of its faults.
    fn silence(&mut self, source: u16) -> Result<(), String> {
        match self {
            Live::Intel(l) => l.silence(source),
            Live::Amd(l) => l.silence(source),
        }
    }
    #[cfg(feature = "ktest")]
    fn on(&self) -> bool {
        match self {
            Live::Intel(l) => l.on(),
            Live::Amd(l) => l.on(),
        }
    }
    /// Hand what the unit recorded to `f`; true if it lost some.
    fn take(&mut self, mut f: impl FnMut(Fault)) -> bool {
        match self {
            Live::Intel(l) => l.take_faults(|x| f(Fault::Intel(x))),
            Live::Amd(l) => l.take_events(|x| f(Fault::Amd(x))),
        }
    }
}

/// What [`block`] did.
pub struct Blocking {
    /// One for each of [`Iommus::units`]; `None` if it is not on.
    units: Vec<Option<IrqSpinLock<Blocked>>>,
    pub allowed: Vec<Allowed>,
    /// The I/O APICs whose pins may have to be let through, and why no
    /// interrupt is remapped.
    ioapics: Vec<remap::IoApic>,
    not_remapped: Option<String>,
    /// Intel: for I/O APICs whose pins name entries of an interrupt table,
    /// their MADT index and their first pin's entry.
    pins: Vec<(usize, u16)>,
    pub warnings: Vec<String>,
}

impl Blocking {
    /// Does unit `n` remap interrupts?
    fn remaps(&self, n: usize) -> bool {
        let unit = self.units.get(n).and_then(|u| u.as_ref());
        unit.is_some_and(|u| match &u.lock().live {
            Live::Intel(l) => l.remaps(),
            Live::Amd(l) => l.remaps(),
        })
    }
    /// How many do.
    fn remapping(&self) -> usize {
        (0..self.units.len()).filter(|n| self.remaps(*n)).count()
    }
}

struct Blocked {
    live: Live,
    /// Faults since it was turned on, and times it lost some.
    faults: u64,
    overflows: u64,
    meter: Meter,
    /// Times it was flooded.
    floods: u64,
    /// It is, so [`storm`] looks at it on a clock.
    flooded: bool,
    #[cfg(feature = "ktest")]
    last: Option<Fault>,
}

static BLOCKING: Once<Blocking> = Once::new();

/// How many faults of each unit are logged one by one; the rest are only
/// counted, so a device that keeps trying can't fill the log.
const LOGGED: u64 = 8;

/// Every ID the requests of the function `of` may carry.
fn requesters(of: Source) -> Vec<u16> {
    crate::pci::get()
        .segments
        .iter()
        .filter(|s| s.number == of.segment)
        .flat_map(|s| cover::requesters(&s.scan.functions, of.id))
        .chain(
            get()
                .cover
                .aliases
                .iter()
                .filter(|a| a.0 == of)
                .map(|a| a.1),
        )
        .collect()
}

/// The devices that need memory while everything is blocked: those
/// `crate::dma` left running, for the ranges firmware reserved for them,
/// and for a display the framebuffer it reads.
fn allowed(i: &Iommus, info: &BootInfo, dma: &Dma, w: &mut Vec<String>) -> Vec<Allowed> {
    let mut v = Vec::new();
    for s in &dma.segments {
        for (bdf, why) in &s.plan.kept {
            let source = Source {
                segment: s.number,
                id: bdf.routing_id(),
            };
            let of = i.cover.functions.iter().find(|f| f.0 == source);
            let Some(&(_, By::Unit(unit))) = of else {
                continue;
            };
            let mut ranges = Vec::new();
            for r in i.cover.reserved.iter().filter(|r| r.source == source) {
                // Firmware marks these ranges reserved in the memory map.
                // One that is not could be memory the kernel uses.
                let ours = info.memory_map().iter().any(|e| {
                    e.kind.is_ram()
                        && e.kind != MemoryKind::AcpiNvs
                        && e.base <= r.last
                        && r.first < e.base + e.len
                });
                if ours {
                    w.push(format!(
                        "reserved range {:#x}-{:#x} is ordinary RAM; not given to its device",
                        r.first, r.last
                    ));
                } else {
                    ranges.push(Range {
                        first: r.first,
                        last: r.last,
                        write: true,
                    });
                }
            }
            if *why == Keep::Display
                && dma.screen_in_ram
                && let Some(fb) = &info.framebuffer
                && fb.pitch * fb.height > 0
            {
                ranges.push(Range {
                    first: fb.phys,
                    last: fb.phys + (fb.pitch * fb.height - 1),
                    write: false,
                });
            }
            if !ranges.is_empty() {
                v.push(Allowed {
                    source,
                    requesters: requesters(source),
                    group: domains::group(source),
                    unit,
                    ranges,
                    refused: None,
                });
            }
        }
    }
    v
}

/// After `dma::init`: turn on every unit the kernel can, with all DMA
/// blocked but for what [`allowed`] lists, and all interrupts but for the
/// I/O APICs' pins the kernel uses.
pub fn block(info: &BootInfo, dma: &Dma) -> &'static Blocking {
    let i = get();
    let mut warnings = Vec::new();
    let mut all = allowed(i, info, dma, &mut warnings);
    #[cfg(feature = "ktest")]
    all.extend(edu::allowed(i));
    let mut units = Vec::new();
    let mut done = Vec::new();
    let (ioapics, not_remapped) = match remap::ioapics() {
        Ok(v) => (v, None),
        Err(why) => (Vec::new(), Some(why)),
    };
    if i.kind != Kind::None
        && let Some(why) = &not_remapped
    {
        warnings.push(format!("interrupts can't be remapped: {why}"));
    }
    let mut pins = Vec::new();
    // AMD: each segment's device table, once built.
    let mut tables: Vec<(u16, Result<Tables, String>)> = Vec::new();
    for (n, u) in i.units.iter().enumerate() {
        // Intel's tables are a unit's own, AMD's a segment's.
        let here = |a: &Allowed| match i.kind {
            Kind::AmdVi => a.source.segment == u.segment,
            _ => a.unit == n,
        };
        let (mut mine, rest): (Vec<_>, Vec<_>) = all.into_iter().partition(here);
        all = rest;
        let on = match i.kind {
            Kind::AmdVi => {
                let here = |io: &&remap::IoApic| io.source.segment == u.segment;
                let here: Vec<_> = ioapics.iter().filter(here).collect();
                let sources = not_remapped.is_none().then_some(&here[..]);
                if !tables.iter().any(|t| t.0 == u.segment) {
                    tables.push((u.segment, amd::tables(&mut mine, sources)));
                }
                let table = tables.iter().find(|t| t.0 == u.segment);
                match table.map(|t| t.1.clone()) {
                    Some(Ok(t)) => match t.base_register() {
                        Some(base) => {
                            amd::turn_on(info, u, base, t, sources, &mut warnings).map(Live::Amd)
                        }
                        None => Err("device table out of reach".into()),
                    },
                    Some(Err(e)) => Err(e),
                    None => Err("no device table".into()),
                }
            }
            _ => intel::turn_on(u, &mut mine).map(|mut live| {
                let here: Vec<_> = ioapics.iter().filter(|io| io.unit == n).collect();
                let sources = not_remapped.is_none().then_some(&here[..]);
                match live.remap(sources, remap::x2apic()) {
                    Ok(mut of) => pins.append(&mut of),
                    Err(e) => warnings.push(format!("unit {n} does not remap interrupts: {e}")),
                }
                Live::Intel(live)
            }),
        };
        done.append(&mut mine);
        units.push(match on {
            Ok(live) => Some(IrqSpinLock::new(
                order::IOMMU_UNIT,
                Blocked {
                    live,
                    faults: 0,
                    overflows: 0,
                    meter: Meter::default(),
                    floods: 0,
                    flooded: false,
                    #[cfg(feature = "ktest")]
                    last: None,
                },
            )),
            Err(e) => {
                warnings.push(format!("unit {n} not turned on: {e}"));
                None
            }
        });
    }
    // A unit that is not on holds nothing back.
    done.retain(|a| units[a.unit].is_some());
    BLOCKING.set(Blocking {
        units,
        allowed: done,
        ioapics,
        not_remapped,
        pins,
        warnings,
    })
}

/// Take what the units recorded since the last call: log the first
/// [`LOGGED`] of each, count the rest, and deal with storms ([`storm`]).
/// Called whenever the idle loop wakes, which a fault makes it do on units
/// that can say so.
pub fn poll_faults() {
    let Some(b) = BLOCKING.get() else { return };
    storm::looking();
    for (n, unit) in b.units.iter().enumerate() {
        let Some(unit) = unit else { continue };
        let mut unit_guard = unit.lock();
        let u = &mut *unit_guard;
        let faults = &mut u.faults;
        let meter = &mut u.meter;
        let now = crate::clock::now_ns();
        let mut storms = Vec::new();
        #[cfg(feature = "ktest")]
        let last = &mut u.last;
        let lost = u.live.take(|f| {
            *faults += 1;
            match f.source() {
                Some(source) if meter.fault(now, source) => storms.push(source),
                Some(_) => {}
                None => meter.lost(now),
            }
            #[cfg(feature = "ktest")]
            {
                *last = Some(f);
            }
            if *faults <= LOGGED {
                log_fault(n, &f);
                if *faults == LOGGED {
                    crate::println!("iommu {n}: further faults are only counted");
                }
            }
        });
        u.overflows += u64::from(lost);
        if lost && u.overflows == 1 {
            crate::println!("iommu {n}: more faults than it can record; some were lost");
        }
        if lost {
            u.meter.lost(now);
        }
        let failed: Vec<_> = storms
            .iter()
            .map(|source| u.live.silence(*source).err())
            .collect();
        storm::watch(n, u, now);
        drop(unit_guard);
        for (source, failed) in storms.into_iter().zip(failed) {
            storm::stop(n, source, failed);
        }
    }
}

/// A requester ID as the log shows it.
fn id_name(id: u16) -> String {
    format!("{:02x}:{:02x}.{}", id >> 8, id >> 3 & 31, id & 7)
}

fn log_fault(n: usize, f: &Fault) {
    let name = id_name;
    match f {
        Fault::Intel(f) => {
            let why = match fault::reason(f.reason) {
                Some(why) => why.into(),
                None => format!("reason {:#x}", f.reason),
            };
            let what = if f.interrupt {
                "interrupt entry"
            } else {
                match f.access {
                    fault::Access::Write => "write to",
                    fault::Access::Read => "read of",
                    fault::Access::Page => "page request for",
                    fault::Access::Atomic => "atomic access to",
                }
            };
            crate::println!(
                "iommu {n}: blocked {}: {what} {:#x} ({why})",
                name(f.source),
                f.address
            );
        }
        Fault::Amd(event::Event {
            kind: event::Kind::PageFault {
                write, interrupt, ..
            },
            source: Some(source),
            address,
        }) => {
            let what = match (interrupt, write) {
                (true, _) => "interrupt",
                (_, true) => "write to",
                _ => "read of",
            };
            crate::println!("iommu {n}: blocked {}: {what} {address:#x}", name(*source));
        }
        Fault::Amd(e) => {
            let from = e.source.map_or("the unit itself".into(), name);
            crate::println!(
                "iommu {n}: {:?} from {from}, address {:#x}",
                e.kind,
                e.address
            );
        }
    }
}

/// What [`block`] did, after [`report`]'s lines.
pub fn report_blocking(b: &Blocking) {
    let i = get();
    if i.kind == Kind::None {
        crate::println!(
            "boot DMA window: open; with no IOMMU, a device's own bridge is all that can stop it"
        );
        return;
    }
    let mut warnings = b.warnings.len();
    for w in &b.warnings {
        crate::println!("iommu: warning: {w}");
    }
    let mut reach = 0;
    for a in &b.allowed {
        let id = a.source.id;
        let name = format!(
            "{:04x}:{:02x}:{:02x}.{}",
            a.source.segment,
            id >> 8,
            id >> 3 & 31,
            id & 7
        );
        if let Some(why) = a.refused {
            warnings += 1;
            crate::println!("iommu: warning: {name} blocked from its reserved memory: {why:?}");
            continue;
        }
        reach += 1;
        for r in &a.ranges {
            let how = if r.write { "reads and writes" } else { "reads" };
            crate::println!("iommu: {name} {how} {:#x}-{:#x} only", r.first, r.last);
        }
    }
    let on = b.units.iter().flatten().count();
    let of = b.units.len();
    crate::println!(
        "iommu: blocking DMA with {on} of {of} units; {reach} devices reach memory reserved for them; {warnings} warnings"
    );
    report_window(i, on == of);
    remap::report();
}

/// Whether devices could reach memory between the firmware and now
/// (design/threat-model.md, "boot DMA window"). A unit the firmware left on
/// is only that: what its tables or registers let through isn't looked at.
fn report_window(i: &Iommus, blocking: bool) {
    let guarded = |u: &Unit| match &u.state {
        Some((
            _,
            State::Vtd {
                status,
                protected_memory,
                ..
            },
        )) => status.translation || *protected_memory,
        Some((_, State::AmdVi { control, .. })) => control.enabled,
        None => false,
    };
    let left_on = i.units.iter().filter(|u| guarded(u)).count();
    let of = i.units.len();
    if left_on == of {
        crate::println!(
            "boot DMA window: the firmware left all {of} units on; what they let through is not checked"
        );
    } else if !blocking {
        crate::println!("boot DMA window: open; not every unit blocks DMA");
    } else if let Some(us) = crate::since_entry_us() {
        crate::println!(
            "boot DMA window: open until {} ms after the kernel's entry; the firmware left {} of {of} units off",
            us.div_ceil(1000),
            of - left_on
        );
    } else {
        crate::println!(
            "boot DMA window: open until now; the firmware left {} of {of} units off",
            of - left_on
        );
    }
}
