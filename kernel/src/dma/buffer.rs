//! Devices drivers run, and the memory they share with them (Phase 1c;
//! design/drivers.md, "Hardware access: the only doors").
//!
//! A driver claims a device ([`Device::claim`]): its bus mastering, and that
//! of the bridges above it, is on for as long as it holds the claim, and an
//! IOMMU lets it reach the driver's buffers ([`Buffer`]) and nothing else.
//! The driver tells the device where a buffer is by an [`Iova`], which only
//! a buffer gives out.
//!
//! With no unit before a device it reaches all memory while its bus
//! mastering is on. Its buffers then come from a region of their own that
//! holds nothing else, so a device that still writes to a buffer that was
//! given back hits other devices' buffers at worst, and not the kernel.
//! Below a hotplug port only what was there at boot gets that far
//! ([`ports`]).
//!
//! There are no threads yet, and only the boot CPU claims devices, so claims do
//! not race.

#![allow(
    clippy::expect_used,
    reason = "older than the rule: each is a check that stops the kernel"
)]

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::marker::PhantomData;

use optimal_iommu::cover::Source;
use optimal_iommu::space::Space;
use optimal_mm::PAGE_SIZE;
use optimal_pci::addr::Bdf;
use optimal_pci::header::{COMMAND_STATUS, command};
use optimal_pci::scan::Function;

use super::ports;
use crate::iommu::domains::{self, Place};
use crate::mm::frames::{self, phys_to_virt};
use crate::sync::{IrqSpinLock, order};

/// The region for devices no unit covers: 4 MiB, taken when the first one is
/// claimed, for good.
const REGION_ORDER: usize = 10;
static REGION: IrqSpinLock<Option<Space>> = IrqSpinLock::new(order::DMA_REGION, None);

/// Devices claimed now, by segment.
static CLAIMED: IrqSpinLock<Vec<(u16, Bdf)>> = IrqSpinLock::new(order::DMA_CLAIMED, Vec::new());

/// A device a driver runs.
pub struct Device {
    source: Source,
    bdf: Bdf,
    /// The domain it is in; `None` if nothing stands between it and memory.
    place: Option<Place>,
    /// It can't send addresses from here on.
    limit: u64,
}

/// The bridges above a device, from the CPU down.
pub fn above(segment: u16, bdf: Bdf) -> impl Iterator<Item = Bdf> {
    // In scan order a bridge comes before what is below it.
    crate::pci::get()
        .functions()
        .filter(move |(s, f)| *s == segment && f.leads_to(bdf.bus()))
        .map(|(_, f)| f.bdf)
}

/// Turn a function's bus mastering on or off; true if it now is that way.
pub fn bus_mastering(segment: u16, bdf: Bdf, on: bool) -> bool {
    let pci = crate::pci::get();
    let is_on = |c: u16| c != u16::MAX && c & command::BUS_MASTER != 0;
    let now = pci.read(segment, bdf, COMMAND_STATUS) as u16;
    if now == u16::MAX {
        // Gone.
        return !on;
    }
    if is_on(now) == on {
        return true;
    }
    is_on(pci.set_command(segment, bdf, now ^ command::BUS_MASTER)) == on
}

impl Device {
    /// Take the device `f`, which can send addresses of `bits` bits. Nothing
    /// else may drive it: not another driver, nor firmware, whose USB
    /// controllers and screen the kernel leaves alone.
    pub fn claim(segment: u16, f: &Function, bits: u32) -> Result<Device, String> {
        let source = Source {
            segment,
            id: f.bdf.routing_id(),
        };
        let kept = super::get()
            .segments
            .iter()
            .any(|s| s.number == segment && s.plan.kept.iter().any(|(bdf, _)| *bdf == f.bdf));
        if kept || f.bridge.is_some() {
            return Err("it is not for drivers".into());
        }
        {
            let mut claimed = CLAIMED.lock();
            if claimed.contains(&(segment, f.bdf)) {
                return Err("another driver has it".into());
            }
            claimed.push((segment, f.bdf));
        }
        let place = domains::enter(source).inspect_err(|_| {
            CLAIMED.lock().retain(|c| *c != (segment, f.bdf));
        })?;
        // From here on dropping it gives everything back.
        let device = Device {
            source,
            bdf: f.bdf,
            place,
            limit: 1u64.checked_shl(bits).unwrap_or(u64::MAX),
        };
        let closed = || match place {
            None => ports::refused(segment, f.bdf),
            Some(_) => None,
        };
        if let Some(why) = closed() {
            return Err(ports::refusal(why));
        }
        if !crate::pci::get().is_still(segment, f) {
            return Err("it is gone, or another device is in its place".into());
        }
        for bdf in above(segment, f.bdf).chain([f.bdf]) {
            if !bus_mastering(segment, bdf, true) {
                return Err(format!("no bus mastering for {bdf:?}"));
            }
        }
        // Unless it was swapped just now.
        if let Some(why) = closed() {
            return Err(ports::refusal(why));
        }
        Ok(device)
    }

    /// The domain it is in, if a unit covers it.
    pub fn place(&self) -> Option<Place> {
        self.place
    }

    /// A zeroed buffer of `len` values for this device, which may only read
    /// it unless `write`.
    pub fn buffer<T: Plain>(&self, len: usize, write: bool) -> Result<Buffer<'_, T>, String> {
        let bytes = len.checked_mul(size_of::<T>()).ok_or("too long")? as u64;
        let pages = bytes.div_ceil(PAGE_SIZE).max(1);
        let (phys, iova) = match self.place {
            Some(place) => {
                let order = pages.next_power_of_two().ilog2() as usize;
                let phys = frames::alloc(order).ok_or("no memory")?;
                zero(phys, PAGE_SIZE << order);
                match domains::map(place, phys, pages, write, self.limit) {
                    Ok(iova) => (phys, iova),
                    Err(domains::Failed::Unmapped(why)) => {
                        frames::free(phys, order).expect("just allocated");
                        return Err(why);
                    }
                    // The device may reach it: never to be used again.
                    Err(domains::Failed::Unknown(why)) => return Err(why),
                }
            }
            None => {
                let phys = region_take(pages, self.limit)?;
                zero(phys, pages * PAGE_SIZE);
                (phys, phys)
            }
        };
        Ok(Buffer {
            device: self,
            phys,
            iova,
            pages,
            len,
            of: PhantomData,
        })
    }
}

impl Drop for Device {
    /// Its bus mastering goes off, with that of the bridges no one else
    /// needs, nearest the device first; and its unit blocks it.
    fn drop(&mut self) {
        let segment = self.source.segment;
        let warn = |what: &str| {
            let name = crate::pci::bdf_name(segment, self.bdf);
            crate::println!("dma: warning: giving back {name}: {what}");
        };
        if !bus_mastering(segment, self.bdf, false) {
            warn("its bus mastering stays on");
        }
        let others: Vec<Bdf> = CLAIMED
            .lock()
            .iter()
            .filter(|c| c.0 == segment && c.1 != self.bdf)
            .map(|c| c.1)
            .collect();
        let needed = |bridge: Bdf| {
            let kept = super::get()
                .segments
                .iter()
                .any(|s| s.number == segment && s.plan.kept_bridges.contains(&bridge));
            kept || others
                .iter()
                .any(|o| above(segment, *o).any(|b| b == bridge))
        };
        let bridges: Vec<Bdf> = above(segment, self.bdf).filter(|b| !needed(*b)).collect();
        for bridge in bridges.into_iter().rev() {
            if !bus_mastering(segment, bridge, false) {
                warn("a bridge's bus mastering stays on");
            }
        }
        if let Some(place) = self.place
            && let Err(why) = domains::leave(self.source, place)
        {
            // It stays claimed, so nothing else gets it in this state.
            warn(&why);
            return;
        }
        CLAIMED.lock().retain(|c| *c != (segment, self.bdf));
    }
}

fn zero(phys: u64, bytes: u64) {
    // SAFETY: memory just allocated, in the direct map, whole pages.
    unsafe { (phys_to_virt(phys) as *mut u8).write_bytes(0, bytes as usize) };
}

fn region_take(pages: u64, limit: u64) -> Result<u64, String> {
    let mut region = REGION.lock();
    let space = match &mut *region {
        Some(s) => s,
        None => {
            let base = frames::alloc(REGION_ORDER).ok_or("no memory for the DMA region")?;
            region.insert(Space::new(base, base + (PAGE_SIZE << REGION_ORDER)))
        }
    };
    let at = space.take(pages, limit);
    at.ok_or_else(|| "no room for it in the DMA region".into())
}

/// Types a device may fill with anything: every bit pattern is a value.
///
/// # Safety
/// That must be so, and the type must have no padding.
pub unsafe trait Plain: Copy {}
// SAFETY: integers.
unsafe impl Plain for u8 {}
// SAFETY: integers.
unsafe impl Plain for u16 {}
// SAFETY: integers.
unsafe impl Plain for u32 {}
// SAFETY: integers.
unsafe impl Plain for u64 {}

/// An address as a device sees it: inside a buffer of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Iova(u64);

impl Iova {
    /// For the device's registers and descriptors.
    pub fn raw(self) -> u64 {
        self.0
    }
}

/// Memory shared with a device. The device may change it at any time, so it
/// is only ever copied in and out, never borrowed. When it is dropped the
/// device can't reach it any more.
pub struct Buffer<'d, T> {
    device: &'d Device,
    phys: u64,
    iova: u64,
    pages: u64,
    len: usize,
    of: PhantomData<T>,
}

impl<T: Plain> Buffer<'_, T> {
    fn at(&self, n: usize) -> *mut T {
        assert!(
            n < self.len,
            "{n} is past the end of a buffer of {}",
            self.len
        );
        (phys_to_virt(self.phys) as *mut T).wrapping_add(n)
    }

    pub fn read(&self, n: usize) -> T {
        // SAFETY: in bounds and aligned (the buffer starts a page), in
        // memory that is this buffer's; any value is valid.
        unsafe { self.at(n).read_volatile() }
    }

    pub fn write(&mut self, n: usize, value: T) {
        // SAFETY: as in `read`.
        unsafe { self.at(n).write_volatile(value) }
    }

    /// Where the device finds value `n`.
    pub fn iova(&self, n: usize) -> Iova {
        assert!(
            n < self.len,
            "{n} is past the end of a buffer of {}",
            self.len
        );
        Iova(self.iova + (n * size_of::<T>()) as u64)
    }

    /// Where it is in memory (tests).
    #[cfg(feature = "ktest")]
    pub fn phys(&self) -> u64 {
        self.phys
    }
}

impl<T> Drop for Buffer<'_, T> {
    fn drop(&mut self) {
        let Some(place) = self.device.place else {
            let mut region = REGION.lock();
            let space = region.as_mut().expect("it came from the region");
            assert_eq!(space.give_back(self.phys), Some(self.pages));
            return;
        };
        if let Err(why) = domains::unmap(place, self.iova) {
            // Then the device may still reach it: leaked, not reused.
            crate::println!(
                "dma: warning: {} pages at {:#x} are lost, as a device may still use them: {why}",
                self.pages,
                self.phys
            );
            return;
        }
        let order = self.pages.next_power_of_two().ilog2() as usize;
        frames::free(self.phys, order).expect("allocated by `Device::buffer`");
    }
}
