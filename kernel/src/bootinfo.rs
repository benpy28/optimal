//! Everything the kernel needs from the bootloader, copied into kernel-owned
//! memory first thing.
//!
//! Limine's responses live in bootloader-reclaimable memory, which the
//! kernel will hand to its allocator once it runs on its own page tables.
//! So nothing may keep pointing into them: this module copies the memory
//! map, the command line and the framebuffer description into statics, and
//! afterwards only these copies are used.

use limine::framebuffer::MemoryModel;
use limine::memory_map::EntryType;
use optimal_console::screen::{Channel, Mode, Refused, Screen};

use crate::boot;
use crate::sync::Once;

/// Most memory map entries accepted. Real PCs report tens; a map longer
/// than this is refused at boot with a clear message rather than truncated.
pub const MAX_MAP_ENTRIES: usize = 512;
/// Longest command line kept; a longer one is refused at boot.
pub const MAX_CMDLINE: usize = 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Usable,
    Reserved,
    AcpiReclaimable,
    AcpiNvs,
    Bad,
    BootloaderReclaimable,
    KernelAndModules,
    Framebuffer,
    /// A type this kernel doesn't know: treated as reserved.
    Unknown(u64),
}

impl Kind {
    fn from_limine(t: EntryType) -> Kind {
        match t {
            EntryType::USABLE => Kind::Usable,
            EntryType::RESERVED => Kind::Reserved,
            EntryType::ACPI_RECLAIMABLE => Kind::AcpiReclaimable,
            EntryType::ACPI_NVS => Kind::AcpiNvs,
            EntryType::BAD_MEMORY => Kind::Bad,
            EntryType::BOOTLOADER_RECLAIMABLE => Kind::BootloaderReclaimable,
            EntryType::EXECUTABLE_AND_MODULES => Kind::KernelAndModules,
            EntryType::FRAMEBUFFER => Kind::Framebuffer,
            // SAFETY: EntryType is a transparent wrapper around the raw u64.
            other => Kind::Unknown(unsafe { core::mem::transmute::<EntryType, u64>(other) }),
        }
    }

    /// Is this RAM the kernel may map in its direct map (as opposed to MMIO
    /// or holes)?
    pub fn is_ram(self) -> bool {
        matches!(
            self,
            Kind::Usable
                | Kind::AcpiReclaimable
                | Kind::AcpiNvs
                | Kind::BootloaderReclaimable
                | Kind::KernelAndModules
        )
    }
}

#[derive(Clone, Copy, Debug)]
pub struct MapEntry {
    pub base: u64,
    pub len: u64,
    pub kind: Kind,
}

#[derive(Clone, Copy, Debug)]
pub struct Framebuffer {
    /// Physical address (from the HHDM address Limine gave).
    pub phys: u64,
    pub width: u64,
    pub height: u64,
    pub pitch: u64,
    pub bpp: u16,
    /// Its shape and pixel format, if it can be drawn on.
    pub screen: Result<Screen, Refused>,
}

/// The module line's string that marks the CPU microcode blob
/// (bootloader/DESIGN.md, "Microcode module").
const MICROCODE_STRING: &[u8] = b"microcode";

/// The CPU microcode module, as the bootloader reported it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Microcode {
    None,
    /// Physical address and length. The memory is never handed to the
    /// allocator (frames::reclaim_bootloader_memory leaves it out), because
    /// every other CPU needs it too, and the boot CPU again after sleep.
    At {
        phys: u64,
        len: u64,
    },
    /// More than one module claims to be it, or it is not in memory the
    /// loader owns.
    Unusable(&'static str),
}

pub struct BootInfo {
    map: [MapEntry; MAX_MAP_ENTRIES],
    map_len: usize,
    /// Offset of Limine's higher-half direct map. Only valid until the
    /// kernel switches to its own page tables.
    pub hhdm: u64,
    pub kernel_phys: u64,
    pub kernel_virt: u64,
    cmdline: [u8; MAX_CMDLINE],
    cmdline_len: usize,
    pub framebuffer: Option<Framebuffer>,
    /// Physical address of the ACPI RSDP, if the bootloader found one.
    pub rsdp: Option<u64>,
    pub microcode: Microcode,
}

impl BootInfo {
    pub fn memory_map(&self) -> &[MapEntry] {
        &self.map[..self.map_len]
    }

    pub fn cmdline(&self) -> &str {
        // Checked to be UTF-8 when captured.
        core::str::from_utf8(&self.cmdline[..self.cmdline_len]).unwrap_or("")
    }
}

static INFO: Once<BootInfo> = Once::new();

/// The captured boot information. Panics if called before `capture`.
pub fn get() -> &'static BootInfo {
    INFO.get().expect("boot info read before it was captured")
}

/// Copy everything out of Limine's responses. Call once, first thing after
/// the serial port is up. Panics with a clear reason if a required response
/// is missing or something doesn't fit.
pub fn capture() -> &'static BootInfo {
    let map = boot::MEMORY_MAP
        .get_response()
        .expect("bootloader gave no memory map");
    let hhdm = boot::HHDM
        .get_response()
        .expect("bootloader gave no direct-map offset")
        .offset();
    let exe = boot::EXECUTABLE_ADDRESS
        .get_response()
        .expect("bootloader gave no kernel address");
    if let Some(mode) = boot::PAGING_MODE.get_response() {
        assert!(
            mode.mode() == limine::paging::Mode::FOUR_LEVEL,
            "bootloader enabled a paging mode other than 4-level"
        );
    }

    let entries = map.entries();
    assert!(
        entries.len() <= MAX_MAP_ENTRIES,
        "memory map has {} entries, more than the {} supported",
        entries.len(),
        MAX_MAP_ENTRIES
    );
    let mut info = BootInfo {
        map: [MapEntry {
            base: 0,
            len: 0,
            kind: Kind::Reserved,
        }; MAX_MAP_ENTRIES],
        map_len: entries.len(),
        hhdm,
        kernel_phys: exe.physical_base(),
        kernel_virt: exe.virtual_base(),
        cmdline: [0; MAX_CMDLINE],
        cmdline_len: 0,
        framebuffer: None,
        rsdp: None,
        microcode: Microcode::None,
    };
    for (slot, e) in info.map.iter_mut().zip(entries) {
        *slot = MapEntry {
            base: e.base,
            len: e.length,
            kind: Kind::from_limine(e.entry_type),
        };
    }

    let cmdline = boot::cmdline().as_bytes();
    assert!(
        cmdline.len() <= MAX_CMDLINE,
        "kernel command line is {} bytes, more than the {} supported",
        cmdline.len(),
        MAX_CMDLINE
    );
    info.cmdline[..cmdline.len()].copy_from_slice(cmdline);
    info.cmdline_len = cmdline.len();

    if let Some(fb) = boot::FRAMEBUFFER
        .get_response()
        .and_then(|r| r.framebuffers().next())
    {
        let screen = if fb.memory_model() == MemoryModel::RGB {
            Screen::new(&Mode {
                width: fb.width(),
                height: fb.height(),
                pitch: fb.pitch(),
                bits_per_pixel: fb.bpp(),
                red: Channel {
                    size: fb.red_mask_size(),
                    shift: fb.red_mask_shift(),
                },
                green: Channel {
                    size: fb.green_mask_size(),
                    shift: fb.green_mask_shift(),
                },
                blue: Channel {
                    size: fb.blue_mask_size(),
                    shift: fb.blue_mask_shift(),
                },
            })
        } else {
            // Limine knows no other model today.
            Err(Refused::Channels)
        };
        info.framebuffer = Some(Framebuffer {
            phys: (fb.addr() as u64).wrapping_sub(hhdm),
            width: fb.width(),
            height: fb.height(),
            pitch: fb.pitch(),
            bpp: fb.bpp(),
            screen,
        });
    }
    // Base revision 3 gives the RSDP's physical address. Older Limine
    // revisions gave an HHDM address; such an address can't be physical
    // (it is in the upper half), so it is converted rather than misread.
    info.rsdp = boot::RSDP
        .get_response()
        .map(|r| r.address() as u64)
        .filter(|&a| a != 0)
        .map(|a| if a >= hhdm { a - hhdm } else { a });
    info.microcode = find_microcode(&info);
    INFO.set(info)
}

fn find_microcode(info: &BootInfo) -> Microcode {
    let mut marked = boot::MODULES
        .get_response()
        .map_or(&[][..], |r| r.modules())
        .iter()
        .filter(|m| m.string().to_bytes() == MICROCODE_STRING);
    let Some(m) = marked.next() else {
        return Microcode::None;
    };
    if marked.next().is_some() {
        return Microcode::Unusable("more than one microcode module");
    }
    let (phys, len) = ((m.addr() as u64).wrapping_sub(info.hhdm), m.size());
    // The kernel reads it through its own direct map, which covers what the
    // memory map lists, so it must be listed. Limine puts a module whose
    // hash it checked in bootloader-reclaimable memory (seen with 9.6.7),
    // not in module memory as for the others.
    let listed = info.memory_map().iter().any(|e| {
        matches!(e.kind, Kind::KernelAndModules | Kind::BootloaderReclaimable)
            && phys >= e.base
            && phys
                .checked_add(len)
                .is_some_and(|end| end <= e.base + e.len)
    });
    if listed {
        Microcode::At { phys, len }
    } else {
        Microcode::Unusable("the microcode module is outside the loader's memory in the memory map")
    }
}
