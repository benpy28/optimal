//! From a verified kernel file to the jump: the ELF load (with KASLR), the
//! kernel's Limine requests, the memory map, the page tables, the
//! responses, the machine state the protocol promises, the APs and the
//! trampoline. Firmware-specific steps go through `Firmware`.

use crate::display::Display;
use crate::mem::{Arena, BELOW_4G, PAGE, PtArena};
use crate::platform::{self, Identity};
use crate::sys::{self, Use};
use crate::trampoline::{self as handoff, Block};
use crate::{hw, mp, println};
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::convert::Infallible;
use core::ptr;
use optimal_boot_core::acpi::{self, PhysRead};
use optimal_boot_core::memmap::{self, EfiRegion, Event, Override};
use optimal_boot_core::paging::{self, Mapper};
use optimal_boot_core::protocol::{self as lp, Feature, MemmapEntry};
use optimal_boot_core::rng::Drbg;
use optimal_boot_core::{elf, kaslr, scan};

macro_rules! fail {
    ($($arg:tt)*) => { return Err(format!($($arg)*)) };
}

/// A verified file in loader-owned pages.
#[derive(Clone, Copy)]
pub struct File {
    pub phys: u64,
    /// Bytes of pages it occupies.
    pub len: u64,
    /// Bytes of file.
    pub size: u64,
}

pub struct Module {
    pub path: String,
    pub string: String,
    pub file: File,
}

/// Where the files came from (limine_file media fields).
#[derive(Clone, Copy, Default)]
pub struct Media {
    pub optical: bool,
    pub partition_index: u32,
    pub mbr_disk_id: u32,
    pub gpt_disk_uuid: [u8; 16],
    pub gpt_part_uuid: [u8; 16],
}

/// Everything the loader verified, plus the boot's settings.
pub struct Input<'a> {
    pub name: &'static str,
    pub version: &'static str,
    pub feat: hw::Features,
    pub rng: Drbg,
    /// TSC when the loader started (bootloader performance response).
    pub t_init: u64,
    pub kaslr: bool,
    pub resolution: Option<(u32, u32)>,
    /// Optimal Boot's boot slot response (`lp::BootSlot`).
    pub boot_slot: lp::BootSlot,
    pub cmdline: &'a str,
    pub kernel_path: &'a str,
    pub kernel: File,
    pub modules: Vec<Module>,
    pub media: Media,
}

/// Firmware tables the kernel may ask for.
#[derive(Clone, Copy, Default)]
pub struct Tables {
    pub rsdp: Option<u64>,
    pub smbios32: Option<u64>,
    pub smbios64: Option<u64>,
}

/// Sizes for the memory map, taken before the handoff's own allocations.
pub struct MapBounds {
    /// Upper bound on the firmware's regions in the final map.
    pub regions: usize,
    /// Upper bound on the overrides the firmware adds (BIOS: its own
    /// allocations and bad memory; UEFI: none).
    pub overrides: usize,
    /// Upper bound on the end of memory the HHDM must cover.
    pub phys_end: u64,
}

pub trait Firmware {
    /// The firmware type response (lp::FIRMWARE_TYPE_*).
    const FIRMWARE_TYPE: u64;
    /// Free RAM ranges (start, end) to place the kernel in with KASLR.
    fn free_ranges(&mut self) -> Vec<(u64, u64)>;
    /// Sets up the framebuffer (a mode near `want`), if there is one.
    fn display(&mut self, want: Option<(u32, u32)>) -> Option<Display>;
    fn tables(&mut self) -> Tables;
    /// Seconds since the Unix epoch, from the firmware's clock.
    fn date(&mut self) -> Option<i64>;
    /// The TPM event log, when the kernel asks for it (`wanted`).
    fn event_log(&mut self, wanted: bool) -> Option<Vec<u8>>;
    /// Firmware structures that stay mapped for the kernel (base revision
    /// 5 and later): the EFI system table and the like.
    fn mapped_ranges(&mut self, out: &mut Vec<Override>);
    /// The EFI system table, for that request.
    fn efi_system_table(&self) -> Option<u64>;
    fn map_bounds(&mut self, revision: u64) -> Result<MapBounds, String>;
    /// Allocates whatever `with_map` needs, after the handoff's own
    /// allocations.
    fn map_buffers(&mut self, bounds: &MapBounds) -> Result<(), String>;
    /// Calls `f` with the memory map: the firmware's regions and its own
    /// overrides. After `exit`, the final map, with no allocation.
    fn with_map<R>(
        &mut self,
        f: impl FnOnce(&mut dyn Iterator<Item = EfiRegion>, &[Override]) -> R,
    ) -> Result<R, String>;
    /// Leaves the firmware: no allocations or firmware calls after this.
    fn exit(&mut self) -> Result<(), String>;
    /// Stops the machine after `exit` with a message.
    fn die(&self, msg: core::fmt::Arguments) -> !;
    /// The EFI memory map response: (address, size, descriptor size,
    /// descriptor version).
    fn efi_memory_map(&self) -> Option<[u64; 4]>;
}

struct Built {
    entries: usize,
    root: u64,
}

pub fn finish<F: Firmware>(fw: &mut F, input: Input) -> Result<Infallible, String> {
    let Input {
        name,
        version,
        feat,
        mut rng,
        t_init,
        kaslr: cfg_kaslr,
        resolution,
        boot_slot,
        cmdline: entry_cmdline,
        kernel_path,
        kernel: kfile,
        modules,
        media: vi,
    } = input;
    let ksize = kfile.size;
    // ---- The kernel image ----
    // SAFETY: the file pages stay allocated for the whole boot.
    let kbytes: &[u8] =
        unsafe { core::slice::from_raw_parts(kfile.phys as *const u8, ksize as usize) };
    let layout = match elf::parse(kbytes) {
        Ok(l) => l,
        Err(e) => fail!("{}: {}", kernel_path, e.describe()),
    };
    let (slide_min, slide_count) = match elf::slide_range(&layout) {
        Ok(r) => r,
        Err(e) => fail!("{}: {}", kernel_path, e.describe()),
    };
    let slide = if layout.pie && cfg_kaslr {
        slide_min + rng.below(slide_count) * layout.align
    } else {
        slide_min
    };

    let phys_align = layout.align.clamp(PAGE, 2 << 20);
    let mut kphys = None;
    if cfg_kaslr {
        let free = fw.free_ranges();
        for _ in 0..4 {
            if let Some(a) =
                kaslr::pick_physical(&free, layout.span, phys_align, 16 << 20, &mut rng)
                && sys::alloc_at(a, layout.span / PAGE)
            {
                kphys = Some(a);
                break;
            }
        }
    }
    let kphys = match kphys.or_else(|| sys::alloc_aligned(layout.span.div_ceil(PAGE), phys_align)) {
        Some(p) => p,
        None => fail!("out of memory for the kernel image"),
    };
    // SAFETY: we own `span` bytes at kphys (identity mapped).
    let img = unsafe { core::slice::from_raw_parts_mut(kphys as *mut u8, layout.span as usize) };
    elf::load(kbytes, &layout, img);
    if let Err(e) = elf::relocate(&layout, img, slide) {
        fail!("{}: {}", kernel_path, e.describe());
    }

    // ---- What the kernel asks for ----
    let reqs = match scan::scan(img) {
        Ok(s) => s,
        Err(e) => fail!("{}: bad Limine requests: {e:?}", kernel_path),
    };
    let rev = reqs.requested_revision;
    if !(lp::MIN_BASE_REVISION..=lp::MAX_BASE_REVISION).contains(&rev) {
        fail!("kernel asks for Limine base revision {rev}; {name} supports 3 to 6");
    }
    let field = |f: Feature, i: usize| -> Option<u64> {
        let r = reqs.get(f)?;
        let o = r.offset + 48 + 8 * i;
        Some(u64::from_le_bytes(img[o..o + 8].try_into().unwrap()))
    };
    let wants = |f: Feature| reqs.get(f).is_some();

    // Paging mode.
    let (pref, max, min) = match reqs.get(Feature::PagingMode) {
        Some(r) => {
            let m = field(Feature::PagingMode, 0).unwrap();
            if r.revision >= 1 {
                (
                    m,
                    field(Feature::PagingMode, 1).unwrap(),
                    field(Feature::PagingMode, 2).unwrap(),
                )
            } else {
                (m, m, 0)
            }
        }
        None => (0, 0, 0),
    };
    let avail = |m: u64| m == 0 || (m == 1 && feat.la57);
    let mode = if avail(pref) && pref >= min && pref <= max {
        pref
    } else {
        match (min..=max.min(1)).rev().find(|&m| avail(m)) {
            Some(m) => m,
            None => fail!("kernel needs a paging mode this CPU does not have"),
        }
    };
    let levels = if mode == 1 { 5 } else { 4 };

    let mut entry_point = layout.entry.wrapping_add(slide);
    if let Some(e) = field(Feature::EntryPoint, 0) {
        let link = e.wrapping_sub(slide);
        let ok = layout
            .segments()
            .iter()
            .any(|s| s.flags & elf::PF_X != 0 && link >= s.vaddr && link < s.vaddr + s.memsz);
        if !ok {
            fail!("kernel's entry point request is not inside its code");
        }
        entry_point = e;
    }
    let stack_size = field(Feature::StackSize, 0)
        .unwrap_or(0)
        .max(lp::DEFAULT_STACK_SIZE);
    if stack_size > lp::MAX_STACK_SIZE {
        fail!(
            "kernel asks for a {stack_size}-byte stack (limit {})",
            lp::MAX_STACK_SIZE
        );
    }
    let stack_size = stack_size.div_ceil(PAGE) * PAGE;
    let entropy_req = field(Feature::Entropy, 0);

    // ---- Firmware information ----
    let display = fw.display(resolution);
    let Tables {
        rsdp,
        smbios32,
        smbios64,
    } = fw.tables();
    let plat = platform::discover(rsdp);
    let tsc_hz = if wants(Feature::TscFrequency) || wants(Feature::BootloaderPerformance) {
        platform::tsc_frequency(&plat)
    } else {
        None
    };
    // MP: the APIC mode and the processors are decided now, so a kernel
    // that cannot be booted is refused while the firmware can still report it.
    let mut mp_plan = if wants(Feature::Mp) {
        let asked_x2 = field(Feature::Mp, 0).unwrap_or(0) & 1 != 0;
        match mp::prepare(&plat, asked_x2, stack_size, rev) {
            Ok(p) => {
                println!(
                    "MP: {} processor(s), x2APIC {}",
                    p.cpus.len(),
                    if p.x2 { "on" } else { "off" }
                );
                if let Some(why) = p.no_start {
                    println!("MP: WARNING: only the boot processor is reported: {why}");
                }
                Some(p)
            }
            Err(e) => fail!("{e}"),
        }
    } else {
        None
    };
    let date = fw.date();
    let event_log = fw.event_log(wants(Feature::TpmEventLog));
    let keep_kernel_file = wants(Feature::ExecutableFile);

    // ---- Ranges the memory map must know about ----
    let mut overrides: Vec<Override> = Vec::new();
    let exec = lp::MEMMAP_EXECUTABLE_AND_MODULES;
    overrides.push(Override {
        start: kphys,
        end: kphys + layout.span,
        typ: exec,
    });
    if keep_kernel_file {
        overrides.push(Override {
            start: kfile.phys,
            end: kfile.phys + kfile.len,
            typ: exec,
        });
    }
    for m in &modules {
        overrides.push(Override {
            start: m.file.phys,
            end: m.file.phys + m.file.len,
            typ: exec,
        });
    }
    if let Some(d) = &display {
        overrides.push(Override {
            start: d.base,
            end: d.base + d.size,
            typ: lp::MEMMAP_FRAMEBUFFER,
        });
    }
    let mapped = lp::MEMMAP_RESERVED_MAPPED;
    if rev >= 4
        && let Some(a) = rsdp.and_then(|r| acpi::Acpi::new(&Identity, r))
    {
        a.for_each_range(|r| {
            overrides.push(Override {
                start: r.start,
                end: r.start + r.len,
                typ: mapped,
            })
        });
    }
    if rev >= 5 {
        let mem = Identity;
        if let Some(e) = smbios32 {
            let len = mem.u8(e + 5).unwrap_or(31).max(31) as u64;
            overrides.push(Override {
                start: e,
                end: e + len,
                typ: mapped,
            });
            if let (Some(t), Some(l)) = (mem.u32(e + 0x18), mem.u16(e + 0x16)) {
                overrides.push(Override {
                    start: t as u64,
                    end: t as u64 + l as u64,
                    typ: mapped,
                });
            }
        }
        if let Some(e) = smbios64 {
            let len = mem.u8(e + 6).unwrap_or(24).max(24) as u64;
            overrides.push(Override {
                start: e,
                end: e + len,
                typ: mapped,
            });
            if let (Some(t), Some(l)) = (mem.u64(e + 0x10), mem.u32(e + 0x0c)) {
                overrides.push(Override {
                    start: t,
                    end: t + l as u64,
                    typ: mapped,
                });
            }
        }
        fw.mapped_ranges(&mut overrides);
    }

    // ---- Allocations for the handoff (all before the final memory map) ----
    let stack = sys::alloc(stack_size / PAGE, None, Use::Data);
    let code_page = sys::alloc(1, Some(BELOW_4G), Use::Code);
    let block_page = sys::alloc(1, Some(BELOW_4G), Use::Data);
    let (Some(stack), Some(code_page), Some(block_page)) = (stack, code_page, block_page) else {
        fail!("out of memory for the handoff (kernel stack or trampoline pages)");
    };
    // The handoff page's alias: just below the kernel's lowest page (see handoff.rs).
    let code_alias = layout.base.wrapping_add(slide) - PAGE;
    let (tramp, stub64_off, park_off) = handoff::trampoline();
    assert!(tramp.len() < PAGE as usize);

    let bounds = fw.map_bounds(rev)?;
    let desc_cap = bounds.regions;
    let override_cap = overrides.len() + bounds.overrides;
    let entry_cap = 2 * desc_cap + 2 * override_cap + 16;
    let mut scratch = vec![Event::default(); memmap::scratch_needed(desc_cap, override_cap)];
    // A generous bound: firmware-described memory plus our overrides.
    let phys_end = overrides
        .iter()
        .map(|o| o.end)
        .fold(bounds.phys_end.max(4 << 30), u64::max);
    let mut all_overrides: Vec<Override> = Vec::with_capacity(override_cap);
    let hhdm = match kaslr::hhdm_offset(
        levels,
        phys_end,
        if cfg_kaslr { Some(&mut rng) } else { None },
    ) {
        Some(h) => h,
        None => fail!("too much physical memory for the chosen paging mode"),
    };
    // A proven upper bound (paging::table_frames_bound, fuzzed against the
    // real Mapper): at most entry_cap HHDM ranges, the kernel span, and the
    // three single pages mapped below (trampoline, handoff alias, block).
    let pt_frames = paging::table_frames_bound(&paging::TableBudget {
        levels,
        huge_1g: feat.huge_1g,
        hhdm_ranges: entry_cap as u64,
        phys_end,
        kernel_span: layout.span,
        single_pages: 3,
    });
    let Some(mut pt_arena) = PtArena::new(pt_frames) else {
        fail!("out of memory for the handoff (page tables: {pt_frames} pages below 4 GiB)");
    };
    let modes = display.as_ref().map_or(0, |d| d.modes.len().min(256));
    let arena_bytes = 64 * 1024
        + entry_cap as u64 * 32
        + modes as u64 * 48
        + display.as_ref().map_or(0, |d| d.edid.len() as u64)
        + event_log.as_ref().map_or(0, |l| l.len() as u64)
        + entropy_req.unwrap_or(0).min(lp::MAX_ENTROPY_VALUES) * 8
        + modules
            .iter()
            .map(|m| 256 + m.path.len() as u64 + m.string.len() as u64)
            .sum::<u64>()
        + entry_cmdline.len() as u64
        + mp_plan.as_ref().map_or(0, |p| p.arena_bytes());
    let arena_pages = arena_bytes.div_ceil(PAGE);
    let arena = sys::alloc(arena_pages, None, Use::Data);
    let mapbuf = fw.map_buffers(&bounds);
    let (Some(arena), Ok(())) = (arena, mapbuf) else {
        fail!("out of memory for the handoff (memory map and response arena)");
    };
    let mut arena = Arena::new(arena, arena_pages * PAGE);
    let entries_phys = arena.alloc(entry_cap as u64 * 24, 8).unwrap();
    // SAFETY: entry_cap entries fit in the arena block we just took.
    let entries =
        unsafe { core::slice::from_raw_parts_mut(entries_phys as *mut MemmapEntry, entry_cap) };

    let build = |pt_arena: &mut PtArena,
                 entries: &mut [MemmapEntry],
                 scratch: &mut [Event],
                 all: &mut Vec<Override>,
                 regions: &mut dyn Iterator<Item = EfiRegion>,
                 fw_overrides: &[Override]|
     -> Result<Built, &'static str> {
        // Never grows `all` (no allocation once the firmware is left).
        if overrides.len() + fw_overrides.len() > all.capacity() {
            return Err("memory map too large");
        }
        all.clear();
        all.extend_from_slice(&overrides);
        all.extend_from_slice(fw_overrides);
        let n = memmap::build(regions, all, rev, scratch, entries).map_err(|e| match e {
            memmap::MemmapError::OutOfSpace => "memory map too large",
            memmap::MemmapError::FramebufferOverlap => {
                "framebuffer shares a page with firmware tables"
            }
            memmap::MemmapError::BadRange => "firmware memory map is corrupt",
        })?;
        pt_arena.used = 0;
        let mut m = Mapper::new(pt_arena, levels, feat.nx, feat.huge_1g)
            .map_err(|_| "page tables: out of frames")?;
        let mut err = None;
        memmap::hhdm_ranges(&entries[..n], rev, |r| {
            // The HHDM is data: never executable (W^X), on every CPU with NX.
            let flags = paging::Flags {
                write: true,
                exec: false,
                write_combining: r.write_combining,
            };
            if err.is_none()
                && let Err(e) = m.map(pt_arena, hhdm + r.start, r.start, r.end - r.start, flags)
            {
                err = Some(e);
            }
        });
        if err.is_some() {
            return Err("page tables: HHDM mapping failed");
        }
        let mut off = 0;
        while off < layout.span {
            if let Some(p) = elf::page_perms(&layout, layout.base + off) {
                let flags = paging::Flags {
                    write: p.write,
                    exec: p.exec,
                    write_combining: false,
                };
                m.map(
                    pt_arena,
                    layout.base.wrapping_add(slide).wrapping_add(off),
                    kphys + off,
                    PAGE,
                    flags,
                )
                .map_err(|_| "page tables: kernel mapping failed")?;
            }
            off += PAGE;
        }
        m.map(
            pt_arena,
            code_page,
            code_page,
            PAGE,
            paging::Flags {
                write: false,
                exec: true,
                write_combining: false,
            },
        )
        .map_err(|_| "page tables: trampoline mapping failed")?;
        m.map(
            pt_arena,
            code_alias,
            code_page,
            PAGE,
            paging::Flags {
                write: false,
                exec: true,
                write_combining: false,
            },
        )
        .map_err(|_| "page tables: handoff page mapping failed")?;
        m.map(
            pt_arena,
            block_page,
            block_page,
            PAGE,
            paging::Flags {
                write: true,
                exec: false,
                write_combining: false,
            },
        )
        .map_err(|_| "page tables: trampoline mapping failed")?;
        // Check the result the way the CPU will see it.
        let mut t = |v: u64| paging::translate(pt_arena, m.root, levels, feat.nx, v);
        let ok_entry = t(entry_point).is_some_and(|x| x.exec);
        let ok_stack =
            t(hhdm + stack + stack_size - 8).is_some_and(|x| x.write && (!feat.nx || !x.exec));
        let ok_tramp = t(code_alias).is_some_and(|x| x.exec && !x.write && x.phys == code_page)
            && t(hhdm + code_page).is_some_and(|x| x.write && (!feat.nx || !x.exec))
            && t(hhdm + block_page).is_some_and(|x| x.write);
        if !(ok_entry && ok_stack && ok_tramp) {
            return Err("page tables failed the self-check");
        }
        Ok(Built {
            entries: n,
            root: m.root,
        })
    };

    // Dry run with boot services still up, so any problem can be reported.
    let dry = fw.with_map(|regions, fw_overrides| {
        build(
            &mut pt_arena,
            entries,
            &mut scratch,
            &mut all_overrides,
            regions,
            fw_overrides,
        )
    })?;
    if let Err(e) = dry {
        fail!("{e}");
    }
    println!(
        "Page tables: {} of {pt_frames} reserved frames used, in {} block(s)",
        pt_arena.used, pt_arena.count
    );
    println!(
        "Kernel: {} bytes at {:#x}, base revision {rev}, {}-level paging, KASLR {}",
        ksize,
        layout.base.wrapping_add(slide),
        levels,
        if cfg_kaslr { "on" } else { "off" }
    );
    println!("OPTIMAL-BOOT: handing over to the kernel");

    // ---- Exit boot services: no allocations or prints past this point ----
    fw.exit()?;
    hw::cli();

    let after = fw.with_map(|regions, fw_overrides| {
        build(
            &mut pt_arena,
            entries,
            &mut scratch,
            &mut all_overrides,
            regions,
            fw_overrides,
        )
    });
    let built = match after {
        Ok(Ok(b)) => b,
        Ok(Err(e)) => fw.die(format_args!("after leaving the firmware: {e}")),
        Err(_) => fw.die(format_args!(
            "after leaving the firmware: cannot read the memory map"
        )),
    };

    // ---- Machine state ----
    platform::mask_pics(&plat);
    platform::mask_ioapics(&plat, rev);
    let keep_iommu = wants(Feature::KeepIommu);
    // The BSP's APIC mode first: platform::init_lapic programs it in that
    // mode, and the APs are started in it.
    if let Some(p) = &mp_plan
        && !mp::set_mode(p.x2)
    {
        fw.die(format_args!(
            "after leaving the firmware: the local APIC refused the mode change"
        ));
    }
    if rev >= 5 {
        platform::init_lapic(&plat);
        if !keep_iommu {
            platform::disable_iommus(&plat);
        }
    }

    // ---- Responses ----
    let hh = |p: u64| p + hhdm;
    let put_str = |arena: &mut Arena, s: &str| -> u64 {
        let p = arena.alloc(s.len() as u64 + 1, 8).unwrap();
        // SAFETY: p has s.len() + 1 zeroed bytes in the arena.
        unsafe { ptr::copy_nonoverlapping(s.as_ptr(), p as *mut u8, s.len()) };
        p
    };
    fn put<T>(arena: &mut Arena, v: T) -> u64 {
        let p = arena.alloc(core::mem::size_of::<T>() as u64, 8).unwrap();
        // SAFETY: p is 8-aligned with room for a T in the arena.
        unsafe { ptr::write(p as *mut T, v) };
        p
    }
    fn put_words(arena: &mut Arena, words: &[u64]) -> u64 {
        let p = arena.alloc(words.len() as u64 * 8, 8).unwrap();
        for (i, w) in words.iter().enumerate() {
            // SAFETY: inside the block just allocated.
            unsafe { ptr::write((p + 8 * i as u64) as *mut u64, *w) };
        }
        p
    }
    let mut respond = |f: Feature, resp_phys: u64| {
        if let Some(r) = reqs.get(f) {
            let o = r.offset + 40;
            img[o..o + 8].copy_from_slice(&hh(resp_phys).to_le_bytes());
        }
    };

    let cmdline = put_str(&mut arena, entry_cmdline);
    let file = |address: u64, size: u64, path: u64, string: u64| lp::File {
        revision: 0,
        address: hh(address),
        size,
        path: hh(path),
        string: hh(string),
        media_type: if vi.optical {
            lp::MEDIA_TYPE_OPTICAL
        } else {
            lp::MEDIA_TYPE_GENERIC
        },
        unused: 0,
        tftp_ipv4: [0; 4],
        tftp_port: 0,
        partition_index: vi.partition_index,
        mbr_disk_id: vi.mbr_disk_id,
        // SAFETY: Uuid is 16 plain bytes in EFI GUID order, as the spec uses.
        gpt_disk_uuid: unsafe { core::mem::transmute::<[u8; 16], lp::Uuid>(vi.gpt_disk_uuid) },
        gpt_part_uuid: unsafe { core::mem::transmute::<[u8; 16], lp::Uuid>(vi.gpt_part_uuid) },
        part_uuid: lp::Uuid::default(),
    };

    if wants(Feature::BootloaderInfo) {
        let name = put_str(&mut arena, name);
        let ver = put_str(&mut arena, version);
        let p = put_words(&mut arena, &[0, hh(name), hh(ver)]);
        respond(Feature::BootloaderInfo, p);
    }
    if wants(Feature::ExecutableCmdline) {
        let p = put_words(&mut arena, &[0, hh(cmdline)]);
        respond(Feature::ExecutableCmdline, p);
    }
    if wants(Feature::FirmwareType) {
        let p = put_words(&mut arena, &[0, F::FIRMWARE_TYPE]);
        respond(Feature::FirmwareType, p);
    }
    if wants(Feature::StackSize) {
        let p = put_words(&mut arena, &[0]);
        respond(Feature::StackSize, p);
    }
    if wants(Feature::Hhdm) {
        let p = put_words(&mut arena, &[0, hhdm]);
        respond(Feature::Hhdm, p);
    }
    if wants(Feature::PagingMode) {
        let p = put_words(&mut arena, &[0, mode]);
        respond(Feature::PagingMode, p);
    }
    if wants(Feature::EntryPoint) {
        let p = put_words(&mut arena, &[0]);
        respond(Feature::EntryPoint, p);
    }
    if wants(Feature::KeepIommu) {
        let p = put_words(&mut arena, &[0]);
        respond(Feature::KeepIommu, p);
    }
    if let (true, Some(d)) = (wants(Feature::Framebuffer), &display) {
        let fmt =
            |m: &crate::display::Mode| (m.format.bpp, m.format.red, m.format.green, m.format.blue);
        // No allocations after ExitBootServices: pointer arrays live in the arena.
        let mode_count = d.modes.len().min(256);
        let modes_arr = arena.alloc(mode_count as u64 * 8, 8).unwrap();
        for (i, m) in d.modes.iter().take(mode_count).enumerate() {
            let (bpp, r, g, b) = fmt(m);
            let vm = hh(put(
                &mut arena,
                lp::VideoMode {
                    pitch: m.pitch,
                    width: m.width as u64,
                    height: m.height as u64,
                    bpp,
                    memory_model: lp::FRAMEBUFFER_RGB,
                    red_mask_size: r.0,
                    red_mask_shift: r.1,
                    green_mask_size: g.0,
                    green_mask_shift: g.1,
                    blue_mask_size: b.0,
                    blue_mask_shift: b.1,
                },
            ));
            // SAFETY: inside the pointer array just allocated.
            unsafe { ptr::write((modes_arr + 8 * i as u64) as *mut u64, vm) };
        }
        let edid = if d.edid.is_empty() {
            0
        } else {
            let p = arena.alloc(d.edid.len() as u64, 8).unwrap();
            // SAFETY: room for the EDID in the arena.
            unsafe { ptr::copy_nonoverlapping(d.edid.as_ptr(), p as *mut u8, d.edid.len()) };
            hh(p)
        };
        let (bpp, r, g, b) = fmt(&d.current);
        let fb = put(
            &mut arena,
            lp::Framebuffer {
                address: hh(d.base),
                width: d.current.width as u64,
                height: d.current.height as u64,
                pitch: d.current.pitch,
                bpp,
                memory_model: lp::FRAMEBUFFER_RGB,
                red_mask_size: r.0,
                red_mask_shift: r.1,
                green_mask_size: g.0,
                green_mask_shift: g.1,
                blue_mask_size: b.0,
                blue_mask_shift: b.1,
                unused: [0; 7],
                edid_size: d.edid.len() as u64,
                edid,
                mode_count: mode_count as u64,
                modes: hh(modes_arr),
                upright_rotation: 0,
            },
        );
        let arr = put_words(&mut arena, &[hh(fb)]);
        let p = put_words(&mut arena, &[2, 1, hh(arr)]);
        respond(Feature::Framebuffer, p);
    }
    if wants(Feature::MemoryMap) {
        let n = built.entries;
        let ptrs = arena.alloc(n as u64 * 8, 8).unwrap();
        for i in 0..n {
            // SAFETY: n pointers fit in the block just allocated.
            unsafe {
                ptr::write(
                    (ptrs + 8 * i as u64) as *mut u64,
                    hh(entries_phys + 24 * i as u64),
                )
            };
        }
        let p = put_words(&mut arena, &[0, n as u64, hh(ptrs)]);
        respond(Feature::MemoryMap, p);
    }
    if wants(Feature::ExecutableFile) {
        let path = put_str(&mut arena, kernel_path);
        let f = put(&mut arena, file(kfile.phys, ksize, path, cmdline));
        let p = put_words(&mut arena, &[0, hh(f)]);
        respond(Feature::ExecutableFile, p);
    }
    if wants(Feature::Module) && !modules.is_empty() {
        let arr = arena.alloc(modules.len() as u64 * 8, 8).unwrap();
        for (i, m) in modules.iter().enumerate() {
            let path = put_str(&mut arena, &m.path);
            let st = put_str(&mut arena, &m.string);
            let f = hh(put(&mut arena, file(m.file.phys, m.file.size, path, st)));
            // SAFETY: inside the pointer array just allocated.
            unsafe { ptr::write((arr + 8 * i as u64) as *mut u64, f) };
        }
        let p = put_words(&mut arena, &[0, modules.len() as u64, hh(arr)]);
        respond(Feature::Module, p);
    }
    let phys_or_virt = |p: u64, virt: bool| if virt { hh(p) } else { p };
    if let (true, Some(r)) = (wants(Feature::Rsdp), rsdp) {
        let p = put_words(&mut arena, &[0, phys_or_virt(r, rev != 3)]);
        respond(Feature::Rsdp, p);
    }
    if wants(Feature::Smbios) && (smbios32.is_some() || smbios64.is_some()) {
        let v = rev >= 5;
        let p = put_words(
            &mut arena,
            &[
                0,
                smbios32.map_or(0, |a| phys_or_virt(a, v)),
                smbios64.map_or(0, |a| phys_or_virt(a, v)),
            ],
        );
        respond(Feature::Smbios, p);
    }
    if let (true, Some(st)) = (wants(Feature::EfiSystemTable), fw.efi_system_table()) {
        let p = put_words(&mut arena, &[0, phys_or_virt(st, rev >= 5)]);
        respond(Feature::EfiSystemTable, p);
    }
    if let (true, Some(log)) = (wants(Feature::TpmEventLog), &event_log) {
        let a = arena.alloc(log.len() as u64, 8).unwrap();
        // SAFETY: room for the log in the arena.
        unsafe { ptr::copy_nonoverlapping(log.as_ptr(), a as *mut u8, log.len()) };
        let p = put_words(
            &mut arena,
            &[0, lp::TPM_EVENT_LOG_FORMAT_TCG_2, log.len() as u64, hh(a)],
        );
        respond(Feature::TpmEventLog, p);
    }
    if let (true, Some([map, size, dsize, dver])) =
        (wants(Feature::EfiMemoryMap), fw.efi_memory_map())
    {
        let p = put_words(&mut arena, &[0, hh(map), size, dsize, dver]);
        respond(Feature::EfiMemoryMap, p);
    }
    if let (true, Some(t)) = (wants(Feature::DateAtBoot), date) {
        let p = put_words(&mut arena, &[0, t as u64]);
        respond(Feature::DateAtBoot, p);
    }
    if wants(Feature::ExecutableAddress) {
        let p = put_words(&mut arena, &[0, kphys, layout.base.wrapping_add(slide)]);
        respond(Feature::ExecutableAddress, p);
    }
    if let (true, Some(hz)) = (wants(Feature::TscFrequency), tsc_hz) {
        let p = put_words(&mut arena, &[0, hz]);
        respond(Feature::TscFrequency, p);
    }
    if let Some(n) = entropy_req {
        let n = n.min(lp::MAX_ENTROPY_VALUES);
        let a = arena.alloc(n * 8, 8).unwrap();
        for i in 0..n {
            // SAFETY: n values fit in the block just allocated.
            unsafe { ptr::write((a + 8 * i) as *mut u64, rng.next_u64()) };
        }
        let p = put_words(&mut arena, &[0, n, if n == 0 { 0 } else { hh(a) }]);
        respond(Feature::Entropy, p);
    }
    if wants(Feature::OptimalBootSlot) {
        let b = boot_slot;
        let p = put_words(
            &mut arena,
            &[
                b.revision,
                b.slot,
                b.reason,
                b.state_version,
                b.tries_left,
                b.loader_copy,
                b.stored_floor,
            ],
        );
        respond(Feature::OptimalBootSlot, p);
    }
    if let (true, Some(hz)) = (wants(Feature::BootloaderPerformance), tsc_hz) {
        let us = |t: u64| (t as u128 * 1_000_000 / hz as u128) as u64;
        let p = put_words(&mut arena, &[0, 0, us(t_init), us(hw::rdtsc())]);
        respond(Feature::BootloaderPerformance, p);
    }

    // ---- The handoff Block and trampoline (the APs use them too) ----
    // SAFETY: block_page is ours, below 4 GiB, identity mapped.
    let block = unsafe { &mut *(block_page as *mut Block) };
    block.cr3 = built.root;
    block.cr4 = 1 << 5 | if levels == 5 { 1 << 12 } else { 0 };
    block.efer = 1 << 8 | if feat.nx { 1 << 11 } else { 0 };
    block.cr0 = 1 | 1 << 4 | 1 << 16 | 1 << 31;
    block.pat = paging::PAT_VALUE;
    block.gdt = handoff::GDT;
    let gdt_phys = block_page + core::mem::offset_of!(Block, gdt) as u64;
    handoff::set_gdtr(&mut block.gdtr_low, gdt_phys);
    handoff::set_gdtr(&mut block.gdtr_high, hh(gdt_phys));
    block.idtr_zero = [0; 8];
    block.stub64 = code_page + stub64_off as u64;
    block.code_delta = code_alias.wrapping_sub(code_page);
    block.hhdm = hhdm;
    block.low_entry = hh(built.root);
    block.stack_top = hh(stack + stack_size);
    block.entry = entry_point;
    // SAFETY: interrupts are off; clearing CR0.WP lets us write the code page
    // even if the firmware mapped it read-only; WP is restored right after
    // (and the trampoline sets CR0 completely anyway).
    unsafe {
        let cr0: u64;
        core::arch::asm!("mov {}, cr0", out(reg) cr0);
        core::arch::asm!("mov cr0, {}", in(reg) cr0 & !(1 << 16));
        ptr::copy_nonoverlapping(tramp.as_ptr(), code_page as *mut u8, tramp.len());
        core::arch::asm!("mov cr0, {}", in(reg) cr0);
    }

    // ---- MP: start and park the APs, then report the ones that parked ----
    if let Some(plan) = mp_plan.as_mut() {
        let n = plan.cpus.len();
        for i in 0..n {
            plan.infos[i] = arena.alloc(32, 8).unwrap();
            plan.gdts[i] = arena.alloc(8 * handoff::GDT.len() as u64, 8).unwrap();
            let c = plan.cpus[i];
            // processor_id, lapic_id; reserved, goto_address and
            // extra_argument stay 0 (the arena is zeroed).
            // SAFETY: infos[i] has 32 zeroed bytes in the arena.
            unsafe { ptr::write_volatile(plan.infos[i] as *mut [u32; 2], [c.uid, c.apic_id]) };
        }
        let parking = mp::Parking {
            block: block_page,
            tramp: code_page,
            park: code_alias + park_off as u64,
            hhdm,
        };
        mp::start_all(plan, &parking);
        let mut up = 0;
        for i in 0..n {
            if plan.ok[i] {
                plan.up[up] = hh(plan.infos[i]);
                up += 1;
            }
        }
        if up < n {
            println!(
                "OPTIMAL-BOOT: MP: {} of {} application processors did not start; they are not reported",
                n - up,
                n - 1
            );
        }
        let array = put_words(&mut arena, &plan.up[..up]);
        let flags = plan.x2 as u64;
        let p = put_words(
            &mut arena,
            &[0, flags | (plan.bsp as u64) << 32, up as u64, hh(array)],
        );
        respond(Feature::Mp, p);
    }

    // The base revision tag: supported, and loaded with exactly this revision.
    if let Some(t) = reqs.base_revision_tag {
        img[t + 8..t + 16].copy_from_slice(&rev.to_le_bytes());
        img[t + 16..t + 24].copy_from_slice(&0u64.to_le_bytes());
    }

    // ---- Jump ----
    // SAFETY: the trampoline is in place (copied above) and identity mapped.
    unsafe {
        let enter: extern "sysv64" fn(u64) -> ! = core::mem::transmute(code_page as usize);
        enter(block_page)
    }
}
