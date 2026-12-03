//! What the shared handoff (handoff/) needs from a BIOS machine: pages from
//! the stage's allocator, the E820-based memory map, VBE, the CMOS clock,
//! and the ACPI and SMBIOS entry points found by scanning low memory.

use crate::{bios, console, hw, mem, println, vbe};
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use optimal_boot_core::acpi::{Acpi, PhysRead};
use optimal_boot_core::legacy::{self, Cmos};
use optimal_boot_core::memmap::{EfiRegion, Override};
use optimal_boot_core::protocol as lp;
use optimal_boot_handoff::display::Display;
use optimal_boot_handoff::finish::{Firmware, MapBounds, Tables};
use optimal_boot_handoff::platform::Identity;
use optimal_boot_handoff::sys::{Services, Use};

/// Set once the handoff has left the firmware: no more BIOS calls.
static LEFT: AtomicBool = AtomicBool::new(false);
/// The one page below 1 MiB the handoff may ask for (the APs' start page):
/// the start of the disk bounce buffer, unused once every file is read.
static LOW_PAGE_TAKEN: AtomicBool = AtomicBool::new(false);

pub static SERVICES: Services = Services {
    print: console::print,
    alloc: |pages, max, _: Use| match max {
        Some(m) if m < 0x10_0000 => {
            if pages != 1
                || bios::BOUNCE + mem::PAGE - 1 > m
                || LOW_PAGE_TAKEN.swap(true, Ordering::Relaxed)
            {
                return None;
            }
            // SAFETY: the bounce buffer is identity mapped and no disk
            // transfer runs any more.
            unsafe { core::ptr::write_bytes(bios::BOUNCE as *mut u8, 0, mem::PAGE as usize) };
            Some(bios::BOUNCE)
        }
        _ => mem::alloc_pages(pages, max.map(|m| m.saturating_add(1))),
    },
    alloc_at: mem::alloc_at,
    alloc_aligned: |pages, align| mem::alloc_aligned(pages, align, None),
    // The stage's allocator never frees; a block given back stays
    // bootloader-reclaimable.
    free: |_, _| {},
    stall_us: |us| !LEFT.load(Ordering::Relaxed) && bios::wait_us(us),
};

fn cmos(reg: u8) -> u8 {
    hw::outb(0x70, reg);
    hw::inb(0x71)
}

/// Reads the clock between updates: waits for "update in progress" (status
/// A bit 7) to clear, and reads until two readings agree.
fn read_cmos(century_reg: Option<u8>) -> Option<Cmos> {
    let once = || {
        let mut spins = 0;
        while cmos(0x0a) & 0x80 != 0 {
            spins += 1;
            if spins > 1_000_000 {
                return None;
            }
        }
        Some(Cmos {
            second: cmos(0x00),
            minute: cmos(0x02),
            hour: cmos(0x04),
            day: cmos(0x07),
            month: cmos(0x08),
            year: cmos(0x09),
            century: century_reg.map(cmos),
            status_b: cmos(0x0b),
        })
    };
    let mut last = once()?;
    for _ in 0..5 {
        let now = once()?;
        if now == last {
            return Some(now);
        }
        last = now;
    }
    None
}

pub struct Bios {
    rsdp: Option<u64>,
    regions: Vec<EfiRegion>,
    overrides: Vec<Override>,
}

impl Bios {
    pub fn new() -> Bios {
        Bios {
            rsdp: None,
            regions: Vec::new(),
            overrides: Vec::new(),
        }
    }
}

impl Firmware for Bios {
    const FIRMWARE_TYPE: u64 = lp::FIRMWARE_TYPE_X86BIOS;

    fn free_ranges(&mut self) -> Vec<(u64, u64)> {
        let mut free = vec![(0u64, 0u64); 512];
        let n = mem::free_ranges(&mut free);
        free.truncate(n);
        free
    }

    fn display(&mut self, want: Option<(u32, u32)>) -> Option<Display> {
        let d = vbe::setup(want);
        match &d {
            Some(d) => println!(
                "Framebuffer: {}x{}, {} bits per pixel, at {:#x} (VBE)",
                d.current.width, d.current.height, d.current.format.bpp, d.base
            ),
            None => println!("Framebuffer: none (no usable VBE mode)"),
        }
        d
    }

    fn tables(&mut self) -> Tables {
        let mem = Identity;
        self.rsdp = legacy::find_rsdp(&mem);
        let (smbios32, smbios64) = legacy::find_smbios(&mem);
        Tables {
            rsdp: self.rsdp,
            smbios32,
            smbios64,
        }
    }

    fn date(&mut self) -> Option<i64> {
        // The FADT's CENTURY field (offset 108) names the century register.
        let mem = Identity;
        let century = self
            .rsdp
            .and_then(|r| Acpi::new(&mem, r))
            .and_then(|a| a.find(b"FACP"))
            .filter(|&(_, len)| len > 108)
            .and_then(|(addr, _)| mem.u8(addr + 108))
            .filter(|&c| c != 0 && c < 0x80);
        legacy::cmos_unix(&read_cmos(century)?)
    }

    fn event_log(&mut self, _wanted: bool) -> Option<Vec<u8>> {
        None
    }

    fn mapped_ranges(&mut self, _out: &mut Vec<Override>) {}

    fn efi_system_table(&self) -> Option<u64> {
        None
    }

    fn map_bounds(&mut self, revision: u64) -> Result<MapBounds, String> {
        Ok(MapBounds {
            regions: mem::state().e820_count,
            overrides: mem::MAX_OVERRIDES,
            phys_end: mem::phys_end(revision),
        })
    }

    fn map_buffers(&mut self, bounds: &MapBounds) -> Result<(), String> {
        let r = EfiRegion {
            typ: 0,
            start: 0,
            pages: 0,
        };
        let o = Override {
            start: 0,
            end: 0,
            typ: 0,
        };
        self.regions = vec![r; bounds.regions];
        self.overrides = vec![o; bounds.overrides];
        Ok(())
    }

    fn with_map<R>(
        &mut self,
        f: impl FnOnce(&mut dyn Iterator<Item = EfiRegion>, &[Override]) -> R,
    ) -> Result<R, String> {
        let Some((nr, no)) = mem::handoff_map(&mut self.regions, &mut self.overrides) else {
            return Err("memory map too large".into());
        };
        Ok(f(
            &mut self.regions[..nr].iter().copied(),
            &self.overrides[..no],
        ))
    }

    fn exit(&mut self) -> Result<(), String> {
        LEFT.store(true, Ordering::Relaxed);
        Ok(())
    }

    fn die(&self, msg: core::fmt::Arguments) -> ! {
        println!("OPTIMAL-BOOT: FATAL: {msg}");
        hw::reboot()
    }

    fn efi_memory_map(&self) -> Option<[u64; 4]> {
        None
    }
}
