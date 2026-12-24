//! PCI enumeration (Phase 1c, step 1c4a): find every PCI function, so the
//! IOMMU can be found and programmed (1c4b) before anything else uses DMA.
//!
//! Configuration space is read through ECAM, the memory-mapped ranges the
//! MCFG lists, mapped uncached (in 2 MiB pages where the range allows; see
//! `map_mmio`). Only with no usable MCFG entry (the pc machine, very old
//! firmware) are the legacy ports 0xCF8/0xCFC used, for segment 0 and the
//! first 256 bytes of each function. Every bus a segment's configuration
//! space reaches is scanned (`optimal_pci::scan`).
//!
//! Enumeration only reads. Three registers are written here: the command
//! register, by [`Pci::set_command`], for `crate::dma`, the ACS control
//! register, by [`acs::init`], and a port's slot status, by
//! [`Pci::clear_slot_changes`].

use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;

use optimal_acpi::mcfg::Ecam;
use optimal_mm::PAGE_SIZE;
use optimal_pci::addr::{self, Bdf};
use optimal_pci::caps::WalkError;
use optimal_pci::header;
use optimal_pci::scan::{self, Scan, Space, Warning};
use optimal_pci::slot;

use crate::arch::port;
use crate::bootinfo::BootInfo;
use crate::mm::paging::{self, MmioError};
use crate::sync::{IrqSpinLock, Once};

pub mod acs;
#[cfg(feature = "ktest")]
mod tests;

/// How configuration space is reached.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mechanism {
    Ecam,
    /// Configuration mechanism #1 (ports 0xCF8/0xCFC), segment 0 only.
    Legacy,
    /// Neither: no usable MCFG entry and no mechanism #1.
    None,
}

/// One MCFG entry, mapped.
#[derive(Clone, Copy, Debug)]
pub struct Window {
    pub entry: Ecam,
    /// Virtual address of the entry's start bus.
    pub virt: u64,
}

pub struct Segment {
    pub number: u16,
    /// Empty for the legacy ports.
    pub windows: Vec<Window>,
    pub scan: Scan,
}

pub struct Pci {
    pub mechanism: Mechanism,
    pub segments: Vec<Segment>,
    /// MCFG entries that could not be mapped (left out, with a warning).
    pub unmapped: Vec<(Ecam, MmioError)>,
}

impl Pci {
    pub fn warnings(&self) -> usize {
        self.unmapped.len()
            + self
                .segments
                .iter()
                .map(|s| s.scan.warnings.len())
                .sum::<usize>()
    }

    pub fn functions(&self) -> impl Iterator<Item = (u16, &scan::Function)> {
        self.segments
            .iter()
            .flat_map(|s| s.scan.functions.iter().map(move |f| (s.number, f)))
    }

    /// Read a configuration dword (all ones if nothing answers or the
    /// mechanism cannot reach it).
    pub fn read(&self, segment: u16, bdf: Bdf, offset: u16) -> u32 {
        match self.mechanism {
            Mechanism::Ecam => self
                .segments
                .iter()
                .find(|s| s.number == segment)
                .map_or(u32::MAX, |s| ecam_read(&s.windows, bdf, offset)),
            Mechanism::Legacy if segment == 0 => legacy_read(bdf, offset),
            _ => u32::MAX,
        }
    }

    /// Write a function's command register, and read it back, so the write
    /// has reached the function when this returns. The status register in
    /// the other half of the dword is written as 0, which changes nothing
    /// in it (its bits are read-only or cleared by writing 1).
    ///
    /// Returns what it now reads: all ones if the function is gone or the
    /// mechanism cannot reach it.
    pub fn set_command(&self, segment: u16, bdf: Bdf, command: u16) -> u16 {
        let at = header::COMMAND_STATUS;
        let value = u32::from(command);
        match self.mechanism {
            Mechanism::Ecam => {
                if let Some(s) = self.segments.iter().find(|s| s.number == segment)
                    && let Some(a) = ecam_address(&s.windows, bdf, at)
                {
                    // SAFETY: `a` is this function's command and status
                    // dword, mapped uncached and writable; see
                    // `legacy_write_command` for what the write can do.
                    unsafe { core::ptr::write_volatile(a as *mut u32, value) }
                }
            }
            Mechanism::Legacy if segment == 0 => legacy_write_command(bdf, value),
            _ => {}
        }
        self.read(segment, bdf, at) as u16
    }

    /// Is the function the scan found still what answers there?
    pub fn is_still(&self, segment: u16, f: &scan::Function) -> bool {
        self.read(segment, f.bdf, header::ID)
            == u32::from(f.id.device) << 16 | u32::from(f.id.vendor)
    }

    /// Make a port forget the changes in its slot (`optimal_pci::slot`);
    /// `at` is the dword of its slot control and status registers. Only the
    /// status half is written: writing the other is an order to the slot's
    /// hotplug controller.
    pub fn clear_slot_changes(&self, segment: u16, bdf: Bdf, at: u16) {
        match self.mechanism {
            Mechanism::Ecam => {
                if let Some(s) = self.segments.iter().find(|s| s.number == segment)
                    && let Some(a) = ecam_address(&s.windows, bdf, at)
                {
                    // SAFETY: `a + 2` is this port's slot status register,
                    // mapped uncached and writable; a 1 clears the bit it is
                    // written to, and nothing else happens.
                    unsafe { core::ptr::write_volatile((a + 2) as *mut u16, slot::CHANGED) }
                }
            }
            Mechanism::Legacy if segment == 0 => {
                let Ok(a) = addr::legacy_address(bdf, at) else {
                    return;
                };
                let _g = LEGACY.lock();
                // SAFETY: as in `legacy_read`; the upper half of the data
                // port is the slot status register, as above.
                unsafe {
                    port::outl(CONFIG_ADDRESS, a);
                    port::outw(CONFIG_DATA + 2, slot::CHANGED);
                }
            }
            _ => {}
        }
        // A read of the port, so that the write has reached it.
        self.read(segment, bdf, at);
    }
}

#[cfg(feature = "ktest")]
impl Pci {
    /// Tests: write any configuration dword of a device the test drives.
    /// Only where ECAM reaches it; elsewhere nothing happens.
    pub fn write(&self, segment: u16, bdf: Bdf, offset: u16, value: u32) {
        let s = self.segments.iter().find(|s| s.number == segment);
        if let Some(a) = s.and_then(|s| ecam_address(&s.windows, bdf, offset)) {
            // SAFETY: an aligned dword of the function's configuration
            // space, mapped uncached; the tests write the MSI capability of
            // a device nothing else uses.
            unsafe { core::ptr::write_volatile(a as *mut u32, value) }
        }
    }
}

static PCI: Once<Pci> = Once::new();

/// The result of [`init`]. Panics before it.
pub fn get() -> &'static Pci {
    PCI.get().expect("PCI read before init")
}

/// The virtual address of a configuration dword, if a window has it.
fn ecam_address(windows: &[Window], bdf: Bdf, offset: u16) -> Option<u64> {
    let w = windows
        .iter()
        .find(|w| (w.entry.start_bus..=w.entry.end_bus).contains(&bdf.bus()))?;
    let o = addr::ecam_offset(&w.entry, bdf, offset).ok()?;
    Some(w.virt + o)
}

fn ecam_read(windows: &[Window], bdf: Bdf, offset: u16) -> u32 {
    match ecam_address(windows, bdf, offset) {
        // SAFETY: the window maps the entry's whole bus range uncached, and
        // `ecam_offset` gives an aligned dword inside it; a configuration
        // read has no side effects on any function.
        Some(a) => unsafe { core::ptr::read_volatile(a as *const u32) },
        None => u32::MAX,
    }
}

/// Serialises the 0xCF8 write and the 0xCFC access that go together.
static LEGACY: IrqSpinLock<()> = IrqSpinLock::new(());

const CONFIG_ADDRESS: u16 = 0xCF8;
const CONFIG_DATA: u16 = 0xCFC;

fn legacy_read(bdf: Bdf, offset: u16) -> u32 {
    let Ok(a) = addr::legacy_address(bdf, offset) else {
        return u32::MAX;
    };
    let _g = LEGACY.lock();
    // SAFETY: mechanism #1 is present (checked before it is used): 0xCF8
    // selects a register and 0xCFC reads it, with no side effects.
    unsafe {
        port::outl(CONFIG_ADDRESS, a);
        port::inl(CONFIG_DATA)
    }
}

fn legacy_write_command(bdf: Bdf, value: u32) {
    let Ok(a) = addr::legacy_address(bdf, header::COMMAND_STATUS) else {
        return;
    };
    let _g = LEGACY.lock();
    // SAFETY: mechanism #1 is present, as in `legacy_read`. The command
    // register turns a function's I/O and memory decoding, its DMA and its
    // error reporting on and off: it can stop a device, or let one do DMA
    // where firmware last told it to, which is what this kernel starts
    // with; it moves nothing in the memory map.
    unsafe {
        port::outl(CONFIG_ADDRESS, a);
        port::outl(CONFIG_DATA, value);
    }
}

/// Is configuration mechanism #1 there? The address register keeps what is
/// written to it (all 32 bits); on a machine without it the port floats.
/// The old value is put back.
fn legacy_present() -> bool {
    let _g = LEGACY.lock();
    // SAFETY: 0xCF8 is the PCI configuration address register on every PC
    // that has one, and nothing else is at 0xCF8 on one that does not;
    // writing it only selects a register.
    unsafe {
        let old = port::inl(CONFIG_ADDRESS);
        port::outl(CONFIG_ADDRESS, 0x8000_0000);
        let kept = port::inl(CONFIG_ADDRESS) == 0x8000_0000;
        port::outl(CONFIG_ADDRESS, old);
        kept
    }
}

struct EcamSpace<'a>(&'a [Window]);

impl Space for EcamSpace<'_> {
    fn read(&mut self, bdf: Bdf, offset: u16) -> u32 {
        ecam_read(self.0, bdf, offset)
    }
    fn has_bus(&self, bus: u8) -> bool {
        self.0
            .iter()
            .any(|w| (w.entry.start_bus..=w.entry.end_bus).contains(&bus))
    }
}

struct LegacySpace;

impl Space for LegacySpace {
    fn read(&mut self, bdf: Bdf, offset: u16) -> u32 {
        legacy_read(bdf, offset)
    }
    fn has_bus(&self, _: u8) -> bool {
        true
    }
}

pub fn init(info: &BootInfo) -> &'static Pci {
    let entries = match crate::acpi::get() {
        Ok(a) => a
            .mcfg
            .as_ref()
            .map(|m| m.entries.clone())
            .unwrap_or_default(),
        Err(_) => Vec::new(),
    };
    let mut unmapped = Vec::new();
    let mut segments: Vec<Segment> = Vec::new();
    for entry in entries {
        // Usable entries always have a span (optimal_acpi::mcfg).
        let Some(span) = entry.span() else { continue };
        match paging::map_mmio(info, span.start, (span.end - span.start) / PAGE_SIZE) {
            Ok(virt) => {
                let w = Window { entry, virt };
                match segments.iter_mut().find(|s| s.number == entry.segment) {
                    Some(s) => s.windows.push(w),
                    None => segments.push(Segment {
                        number: entry.segment,
                        windows: alloc::vec![w],
                        scan: Scan::default(),
                    }),
                }
            }
            Err(e) => unmapped.push((entry, e)),
        }
    }
    let mechanism = if !segments.is_empty() {
        Mechanism::Ecam
    } else if legacy_present() {
        segments.push(Segment {
            number: 0,
            windows: Vec::new(),
            scan: Scan::default(),
        });
        Mechanism::Legacy
    } else {
        Mechanism::None
    };
    segments.sort_by_key(|s| s.number);
    for s in &mut segments {
        s.scan = match mechanism {
            Mechanism::Ecam => scan::scan(&mut EcamSpace(&s.windows)),
            _ => scan::scan(&mut LegacySpace),
        };
    }
    PCI.set(Pci {
        mechanism,
        segments,
        unmapped,
    })
}

pub fn bdf_name(segment: u16, b: Bdf) -> String {
    alloc::format!("{segment:04x}:{:02x}:{:02x}.{}", b.bus(), b.dev(), b.func())
}

/// The boot log line for a scan warning on `segment`.
pub fn warning_line(segment: u16, w: &Warning) -> String {
    let what = match *w {
        Warning::BusNumbers { bdf, numbers: n } => alloc::format!(
            "bridge {} has bus numbers {}/{}/{} (primary/secondary/subordinate) that do not fit where it is; not followed",
            bdf_name(segment, bdf),
            n.primary,
            n.secondary,
            n.subordinate
        ),
        Warning::Unconfigured { bdf } => {
            alloc::format!(
                "bridge {} left unconfigured by firmware",
                bdf_name(segment, bdf)
            )
        }
        Warning::SharedSecondary { first, second, bus } => alloc::format!(
            "bridges {} and {} both claim bus {bus}; the first keeps it",
            bdf_name(segment, first),
            bdf_name(segment, second)
        ),
        Warning::Caps { bdf, error } => alloc::format!(
            "{} capability list cut short: {}",
            bdf_name(segment, bdf),
            match error {
                WalkError::Loop { from, to } => alloc::format!("{from:#x} loops back to {to:#x}"),
                WalkError::IntoHeader { from, to } =>
                    alloc::format!("{from:#x} points into the header at {to:#x}"),
                WalkError::AllOnes { at } => alloc::format!("all ones at {at:#x}"),
            }
        ),
    };
    alloc::format!("pci: warning: {what}")
}

pub fn report(p: &Pci) {
    for (e, err) in &p.unmapped {
        crate::println!(
            "pci: warning: MCFG segment {} buses {}-{} at {:#x} not mapped: {err:?}",
            e.segment,
            e.start_bus,
            e.end_bus,
            e.base
        );
    }
    for s in &p.segments {
        for w in &s.scan.warnings {
            crate::println!("{}", warning_line(s.number, w));
        }
    }
    for (seg, f) in p.functions() {
        let c = f.class;
        let mut line = alloc::format!(
            "pci {} {:04x}:{:04x} class {:02x}.{:02x}.{:02x}",
            bdf_name(seg, f.bdf),
            f.id.vendor,
            f.id.device,
            c.class,
            c.subclass,
            c.prog_if
        );
        if let Some(n) = f.bridge {
            let _ = write!(line, ", bridge to buses {}-{}", n.secondary, n.subordinate);
        }
        if let Some(e) = f.express {
            let _ = write!(line, ", pcie type {}", e.port_type);
        }
        crate::println!("{line}");
    }
    let mut line = String::from("pci: ");
    match p.mechanism {
        Mechanism::None => line.push_str("none (no MCFG, no configuration ports)"),
        Mechanism::Legacy => line.push_str("legacy ports (no usable MCFG), segment 0 buses 0-255"),
        Mechanism::Ecam => {
            line.push_str("ecam");
            for s in &p.segments {
                let _ = write!(line, ", segment {} buses", s.number);
                for (i, w) in s.windows.iter().enumerate() {
                    let _ = write!(
                        line,
                        "{}{}-{} at {:#x}",
                        if i == 0 { " " } else { " + " },
                        w.entry.start_bus,
                        w.entry.end_bus,
                        w.entry.base
                    );
                }
            }
        }
    }
    let functions = p.functions().count();
    let bridges: usize = p.segments.iter().map(|s| s.scan.bridges()).sum();
    let _ = write!(
        line,
        "; {functions} functions, {bridges} bridges; {} warnings",
        p.warnings()
    );
    crate::println!("{line}");
}
