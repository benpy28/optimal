//! The kernel's own page tables.
//!
//! Limine's tables map everything read-write-execute through a direct map at
//! a fixed address. The kernel replaces them early with its own:
//!
//! - its image section by section: code read+execute, read-only data and the
//!   RELRO region read-only and no-execute, data and bss read-write and
//!   no-execute. All global, so they survive address-space switches.
//! - a direct map of all RAM (never MMIO holes), read-write and no-execute,
//!   with the biggest pages that fit (1 GiB where the CPU has them), at a
//!   random 1 GiB-aligned address (KASLR), so a leaked kernel pointer
//!   doesn't reveal where physical memory is.
//! - the framebuffer, write-combining, inside the direct map region.
//! - kernel stacks in their own random region, each with an unmapped guard
//!   page below it, so a stack overflow faults instead of corrupting memory.
//!
//! Virtual layout of the kernel half (PML4 slots, 512 GiB each):
//!   256..448  direct map region (96 TiB), the map placed at random in it
//!   448..480  kernel stacks region (16 TiB), placed at random in it
//!   480       firmware read window: one page at a random spot, mapped only
//!             while the ACPI reader copies a table out (1c)
//!   481       device registers (MMIO), uncached, from a random 1 GiB-aligned
//!             spot in the slot, one page after another, never unmapped (1c2)
//!   482       kernel image, at a random 2 MiB step (`super::image`)
//!   483..512  never mapped

#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "older than the rule: each is a check that stops the kernel"
)]

use alloc::vec::Vec;

use optimal_cpu::tables::IST_STACKS;
use optimal_mm::PAGE_SIZE;
use optimal_mm::paging::{AddressSpace, Cache, Flags, PageSize, TableMemory, for_each_page};

use crate::arch::{Mmio, cpu};
use crate::bootinfo::BootInfo;
use crate::mm::frames;
use crate::mm::image::symbol_address;
use crate::random;
use crate::sync::{IrqSpinLock, Once, order};

mod tables;

pub use tables::KernelTables;

const GIB: u64 = 1 << 30;
const SLOT: u64 = 512 * GIB;
const KERNEL_HALF: u64 = 0xffff_8000_0000_0000;
pub const DIRECT_REGION: (u64, u64) = (KERNEL_HALF, KERNEL_HALF + 192 * SLOT);
pub const STACK_REGION: (u64, u64) = (KERNEL_HALF + 192 * SLOT, KERNEL_HALF + 224 * SLOT);
pub const WINDOW_REGION: (u64, u64) = (KERNEL_HALF + 224 * SLOT, KERNEL_HALF + 225 * SLOT);
pub const MMIO_REGION: (u64, u64) = (KERNEL_HALF + 225 * SLOT, KERNEL_HALF + 226 * SLOT);

/// An address in PML4 slot 510, which is never mapped. Crash tests use it.
pub const NEVER_MAPPED: u64 = 0xffff_ff00_dead_0000;

/// Boot stack: 64 KiB, with one unmapped guard page below it.
pub const BOOT_STACK_PAGES: u64 = 16;

#[derive(Clone, Copy, Debug)]
pub struct Layout {
    /// Virtual address of physical address 0 in the kernel's direct map.
    pub direct_map: u64,
    /// Lowest address of the boot stack's guard page.
    pub boot_stack_guard: u64,
    /// One past the top of the boot stack.
    pub boot_stack_top: u64,
    #[cfg_attr(
        not(feature = "ktest"),
        expect(dead_code, reason = "only test builds print it")
    )]
    pub kernel_virt: u64,
    pub huge_1g: bool,
    pub nx: bool,
    /// Physical address of the top-level table (CR3).
    pub root: u64,
}

static LAYOUT: Once<Layout> = Once::new();
static KERNEL_SPACE: IrqSpinLock<Option<AddressSpace>> =
    IrqSpinLock::new(order::KERNEL_SPACE, None);

/// The layout chosen at boot. Panics before `build_and_switch`.
pub fn layout() -> &'static Layout {
    LAYOUT.get().expect("kernel page tables not built yet")
}

unsafe extern "C" {
    // Linker-defined section boundaries: only their addresses matter.
    static __kernel_start: u8;
    static __text_end: u8;
    static __rodata_start: u8;
    static __relro_start: u8;
    static __relro_end: u8;
    static __data_start: u8;
    static __kernel_end: u8;
}

/// The kernel image's sections: (start, end, flags, name), page aligned.
pub fn kernel_sections() -> [(u64, u64, Flags, &'static str); 4] {
    let g = |f: Flags| Flags { global: true, ..f };
    let relro_start = symbol_address!(__relro_start);
    [
        (
            symbol_address!(__kernel_start),
            symbol_address!(__text_end),
            g(Flags::READ_EXECUTE),
            "text",
        ),
        (
            symbol_address!(__rodata_start),
            relro_start,
            g(Flags::READ),
            "rodata",
        ),
        (
            relro_start,
            symbol_address!(__relro_end),
            g(Flags::READ),
            "relro",
        ),
        (
            symbol_address!(__data_start),
            symbol_address!(__kernel_end),
            g(Flags::READ_WRITE),
            "data",
        ),
    ]
}

fn map_or_panic(
    space: &AddressSpace,
    mem: &mut KernelTables,
    virt: u64,
    phys: u64,
    size: PageSize,
    flags: Flags,
    what: &str,
) {
    if let Err(e) = space.map(mem, virt, phys, size, flags) {
        panic!("can't map {what} at {virt:#x} -> {phys:#x}: {e:?}");
    }
}

/// The framebuffer's physical pages, [start, end).
fn framebuffer_span(info: &BootInfo) -> Option<(u64, u64)> {
    info.framebuffer.map(|fb| {
        let start = fb.phys & !(PAGE_SIZE - 1);
        let end = (fb.phys + fb.pitch * fb.height).next_multiple_of(PAGE_SIZE);
        (start, end)
    })
}

/// Every physical span the direct map covers, as [start, end), each to be
/// rounded out to whole pages: the RAM entries of the memory map and the
/// framebuffer. `build_and_switch` maps exactly these; the ACPI reader uses
/// the same list to know which firmware pages it can read in place.
pub fn for_each_direct_span(info: &BootInfo, mut f: impl FnMut(u64, u64)) {
    for e in info.memory_map().iter().filter(|e| e.kind.is_ram()) {
        f(e.base, e.base + e.len);
    }
    if let Some((s, e)) = framebuffer_span(info) {
        f(s, e);
    }
}

/// Build the kernel's page tables, switch to them and to a guarded boot
/// stack, and continue in `next` (which never returns). Limine's HHDM, its
/// page tables and its stack are not used again after this.
///
/// # Safety
/// Call once, on the boot CPU, after `frames::init`, with nothing on the
/// current stack that `next` needs.
pub unsafe fn build_and_switch(info: &BootInfo, next: extern "C" fn() -> !) -> ! {
    let f = cpu::features();
    let nx = cpu::nx_enabled();
    let mut mem = KernelTables;
    let space = if nx {
        AddressSpace::new(&mut mem)
    } else {
        AddressSpace::new_without_nx(&mut mem)
    }
    .expect("out of memory for the top-level page table");

    set_cache_types();

    // Kernel image.
    let sections = kernel_sections();
    assert_eq!(
        sections[0].0, info.kernel_virt,
        "kernel loaded at an unexpected address"
    );
    for (start, end, flags, name) in sections {
        let mut v = start;
        while v < end {
            let p = info.kernel_phys + (v - info.kernel_virt);
            map_or_panic(&space, &mut mem, v, p, PageSize::Size4K, flags, name);
            v += PAGE_SIZE;
        }
    }

    // Direct map of RAM, at a random 1 GiB-aligned base.
    let mut top = 0;
    for_each_direct_span(info, |_, end| top = top.max(end));
    let fb = framebuffer_span(info);
    let span = top.next_multiple_of(GIB);
    let slots = (DIRECT_REGION.1 - DIRECT_REGION.0 - span) / GIB + 1;
    assert!(
        span < DIRECT_REGION.1 - DIRECT_REGION.0,
        "more physical address space than the direct map region"
    );
    let direct = DIRECT_REGION.0 + random::below(slots) * GIB;
    let dm = Flags {
        global: true,
        ..Flags::READ_WRITE
    };
    // RAM entries rounded out to whole pages and merged, so neighbours that
    // share a page don't collide and big pages can span entries.
    let mut run: Option<(u64, u64)> = None;
    let map_run = |r: (u64, u64), mem: &mut KernelTables| {
        for_each_page(direct + r.0, r.0, r.1 - r.0, f.huge_1g, |v, p, s| {
            map_or_panic(&space, mem, v, p, s, dm, "direct map");
        });
    };
    for e in info.memory_map().iter().filter(|e| e.kind.is_ram()) {
        let s = e.base & !(PAGE_SIZE - 1);
        let t = (e.base + e.len).next_multiple_of(PAGE_SIZE);
        run = match run {
            Some((rs, re)) if s <= re => Some((rs, re.max(t))),
            Some(prev) => {
                map_run(prev, &mut mem);
                Some((s, t))
            }
            None => Some((s, t)),
        };
    }
    if let Some(prev) = run {
        map_run(prev, &mut mem);
    }
    if let Some((s, t)) = fb {
        let wc = Flags {
            cache: if f.pat {
                Cache::WriteCombining
            } else {
                Cache::Uncached
            },
            ..dm
        };
        for_each_page(direct + s, s, t - s, f.huge_1g, |v, p, size| {
            map_or_panic(&space, &mut mem, v, p, size, wc, "framebuffer");
        });
    }

    // Boot stack with a guard page, at a random 1 GiB-aligned spot.
    let stack_slots = (STACK_REGION.1 - STACK_REGION.0) / GIB;
    let guard = STACK_REGION.0 + random::below(stack_slots) * GIB;
    let stack_phys = frames::alloc(BOOT_STACK_PAGES.trailing_zeros() as usize)
        .expect("out of memory for the boot stack");
    for i in 0..BOOT_STACK_PAGES {
        let v = guard + PAGE_SIZE * (1 + i);
        map_or_panic(
            &space,
            &mut mem,
            v,
            stack_phys + i * PAGE_SIZE,
            PageSize::Size4K,
            dm,
            "boot stack",
        );
    }
    let stack_top = guard + PAGE_SIZE * (1 + BOOT_STACK_PAGES);

    LAYOUT.set(Layout {
        direct_map: direct,
        boot_stack_guard: guard,
        boot_stack_top: stack_top,
        kernel_virt: info.kernel_virt,
        huge_1g: f.huge_1g,
        nx,
        root: space.root,
    });
    *KERNEL_SPACE.lock() = Some(space);

    // SAFETY: the new tables map the kernel image at the addresses it has, the
    // new stack, and so `next`. Global entries left from Limine's tables are
    // flushed by `next` via `finish_switch`.
    unsafe { tables::switch(space.root, stack_top, next) }
}

/// First thing on the new tables: flush stale global entries, then move
/// every pointer that used Limine's HHDM to the new direct map.
pub fn finish_switch() {
    let l = layout();
    // SAFETY: reloading the same CR3 we are running on, plus a global flush.
    unsafe { cpu::load_page_tables(l.root) };
    frames::move_direct_map(l.direct_map);
}

/// Map one 4 KiB page in the kernel's tables (later kernel mappings and
/// tests). The caller flushes nothing: a new mapping has no stale entry.
pub fn map_kernel_page(
    virt: u64,
    phys: u64,
    flags: Flags,
) -> Result<(), optimal_mm::paging::MapError> {
    map_kernel(virt, phys, PageSize::Size4K, flags)
}

/// Map one page of any size in the kernel's tables (global).
fn map_kernel(
    virt: u64,
    phys: u64,
    size: PageSize,
    flags: Flags,
) -> Result<(), optimal_mm::paging::MapError> {
    let guard = KERNEL_SPACE.lock();
    let space = guard.as_ref().expect("kernel page tables not built yet");
    space.map(
        &mut KernelTables,
        virt,
        phys,
        size,
        Flags {
            global: true,
            ..flags
        },
    )
}

/// Unmap one 4 KiB kernel page and flush it from every CPU's TLB: when this
/// returns nobody uses it any more.
pub fn unmap_kernel_page(virt: u64) -> Result<u64, optimal_mm::paging::MapError> {
    let guard = KERNEL_SPACE.lock();
    let space = guard.as_ref().expect("kernel page tables not built yet");
    let r = space.unmap(&mut KernelTables, virt, PageSize::Size4K);
    crate::cpus::shootdown::flush(virt, 1);
    // Nothing keeps track yet of whether a kernel page was written.
    r.map(|old| old.phys)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MmioError {
    /// The range overlaps memory the memory map does not call reserved
    /// (RAM, ACPI tables, the framebuffer...). Mapping it uncached as well
    /// would give the same physical memory two cache types, which x86 does
    /// not allow, and device registers are never there on a sane machine.
    NotReserved {
        phys: u64,
        kind: crate::bootinfo::Kind,
    },
    /// Not page aligned, empty, or past the physical address space.
    BadRange,
    /// The MMIO region is used up (it holds 512 GiB).
    Exhausted,
    Map(optimal_mm::paging::MapError),
}

/// Next free MMIO virtual address (0 until the first mapping picks a
/// random start).
static MMIO_NEXT: IrqSpinLock<u64> = IrqSpinLock::new(order::MMIO_SPACE, 0);

/// Map `pages` pages of device registers starting at page-aligned `phys`,
/// uncached, read-write, no-execute and global. Mappings are never removed: device registers stay mapped for
/// the kernel's lifetime. Each mapping is followed by at least one
/// unmapped guard page, so a read or write running off the end of one
/// device's registers faults instead of reaching the next device's (two
/// MCFG entries for one ECAM, mapped one after the other, would otherwise
/// read as one range).
///
/// A range holding at least one whole 2 MiB-aligned 2 MiB block gets a
/// virtual address with the same offset inside 2 MiB as `phys`, and each
/// such block is mapped with one 2 MiB page (4 KiB pages at the edges): a
/// 256-bus PCI ECAM range (256 MiB) then takes one page directory instead
/// of 128 page tables.
pub fn map_mmio(info: &BootInfo, phys: u64, pages: u64) -> Result<Mmio, MmioError> {
    let len = pages.checked_mul(PAGE_SIZE).ok_or(MmioError::BadRange)?;
    let end = phys.checked_add(len).ok_or(MmioError::BadRange)?;
    if pages == 0 || !phys.is_multiple_of(PAGE_SIZE) || end > 1 << 52 {
        return Err(MmioError::BadRange);
    }
    use crate::bootinfo::Kind;
    if let Some(e) = info.memory_map().iter().find(|e| {
        !matches!(e.kind, Kind::Reserved | Kind::Unknown(_))
            && e.base < end
            && phys < e.base + e.len
    }) {
        return Err(MmioError::NotReserved { phys, kind: e.kind });
    }
    let mut next = MMIO_NEXT.lock();
    if *next == 0 {
        // Leave room for at least 1 GiB of mappings after the start.
        let slots = (MMIO_REGION.1 - MMIO_REGION.0) / GIB - 1;
        *next = MMIO_REGION.0 + random::below(slots) * GIB;
    }
    let big = PageSize::Size2M.bytes();
    let virt = if phys.next_multiple_of(big) + big <= end {
        // The lowest address from `next` on with phys's offset in 2 MiB.
        let v = *next - *next % big + phys % big;
        if v < *next { v + big } else { v }
    } else {
        *next
    };
    if MMIO_REGION.1 < virt || MMIO_REGION.1 - virt < len {
        return Err(MmioError::Exhausted);
    }
    // Taken even if a page below fails to map, so a half-mapped range is
    // never handed out again. The page after it stays unmapped (the guard).
    *next = virt + len + PAGE_SIZE;
    drop(next);
    let flags = Flags {
        cache: Cache::Uncached,
        ..Flags::READ_WRITE
    };
    let mut done = 0;
    while done < len {
        let (p, v) = (phys + done, virt + done);
        let size = if p.is_multiple_of(big) && v.is_multiple_of(big) && len - done >= big {
            PageSize::Size2M
        } else {
            PageSize::Size4K
        };
        map_kernel(v, p, size, flags).map_err(MmioError::Map)?;
        done += size.bytes();
    }
    // SAFETY: just mapped so, and never unmapped; the memory map says it is
    // not RAM. (Registers whose reads do harm are the callers' to avoid:
    // they map what the firmware's tables name.)
    Ok(unsafe { Mmio::new(virt, len) })
}

/// Look up a kernel virtual address in the kernel's tables.
#[cfg(feature = "ktest")]
pub fn translate(virt: u64) -> Option<optimal_mm::paging::Translation> {
    let guard = KERNEL_SPACE.lock();
    guard.as_ref()?.translate(&KernelTables, virt)
}

/// A CPU's stacks, each with an unmapped guard page below it.
#[derive(Clone, Copy, Debug)]
pub struct Stacks {
    /// What it runs on, then one for each slot of the interrupt stack table.
    /// The lowest address of the guard page, or 0 if it has none.
    guards: [u64; 1 + IST_STACKS],
    /// One past the top.
    tops: [u64; 1 + IST_STACKS],
    name: &'static str,
}

/// Pages in each stack of a CPU other than the boot CPU.
const CPU_STACK_PAGES: u64 = 4;

impl Stacks {
    /// The boot CPU's: the boot stack, and `ist` in the kernel's image.
    pub fn boot(ist: [u64; IST_STACKS]) -> Stacks {
        let l = layout();
        let [one, two, three] = ist;
        Stacks {
            guards: [l.boot_stack_guard, 0, 0, 0],
            tops: [l.boot_stack_top, one, two, three],
            name: "boot",
        }
    }

    /// Stacks for another CPU, next to each other at a random 1 GiB-aligned
    /// spot, so that where one CPU's are says nothing about another's.
    /// `None` when out of memory.
    pub fn new() -> Option<Stacks> {
        const STEP: u64 = (1 + CPU_STACK_PAGES) * PAGE_SIZE;
        let count = 1 + IST_STACKS as u64;
        let mut frames = Vec::new();
        for _ in 0..count {
            match frames::alloc(CPU_STACK_PAGES.trailing_zeros() as usize) {
                Some(f) => frames.push(f),
                None => {
                    frames.into_iter().for_each(free_stack);
                    return None;
                }
            }
        }
        // Another stack may be there already: then nothing of these is
        // mapped yet, as they all begin at such a spot.
        let base = (0..64).find_map(|_| {
            let base =
                STACK_REGION.0 + random::below((STACK_REGION.1 - STACK_REGION.0) / GIB) * GIB;
            let first = *frames.first()?;
            map_kernel_page(base + PAGE_SIZE, first, Flags::READ_WRITE)
                .is_ok()
                .then_some(base)
        });
        let Some(base) = base else {
            frames.into_iter().for_each(free_stack);
            return None;
        };
        for (n, &f) in (0..).zip(&frames) {
            for page in 0..CPU_STACK_PAGES {
                let at = base + n * STEP + (1 + page) * PAGE_SIZE;
                if (n, page) != (0, 0)
                    && map_kernel_page(at, f + page * PAGE_SIZE, Flags::READ_WRITE).is_err()
                {
                    // Out of memory for a page table: what is mapped stays
                    // so, and the memory with it. The kernel has bigger
                    // trouble than 64 KiB.
                    return None;
                }
            }
        }
        Some(Stacks {
            guards: core::array::from_fn(|n| base + n as u64 * STEP),
            tops: core::array::from_fn(|n| base + (n as u64 + 1) * STEP),
            name: "CPU's",
        })
    }

    /// One past the top of the stack it runs on.
    pub fn top(&self) -> u64 {
        let [top, ..] = self.tops;
        top
    }

    pub fn ist(&self) -> [u64; IST_STACKS] {
        let [_, ist @ ..] = self.tops;
        ist
    }

    pub fn guard_page_of(&self, address: u64) -> Option<&'static str> {
        self.guards
            .iter()
            .any(|&g| g != 0 && (g..g + PAGE_SIZE).contains(&address))
            .then_some(self.name)
    }
}

fn free_stack(phys: u64) {
    let freed = frames::free(phys, CPU_STACK_PAGES.trailing_zeros() as usize);
    debug_assert!(freed.is_ok());
}

/// The tables a CPU starts on: the kernel's half, and the one page at `page`
/// mapped at its own address, to be read and executed. The top level goes in
/// the page `root`, below 4 GiB, where a CPU can still reach it. Returns the
/// other tables, for [`free_start_up_tables`]; `None` when out of memory.
pub fn start_up_tables(root: u64, page: u64) -> Option<Vec<u64>> {
    struct Tables {
        root: Option<u64>,
        others: Vec<u64>,
    }
    impl TableMemory for Tables {
        fn read(&self, table: u64, index: usize) -> u64 {
            KernelTables.read(table, index)
        }
        fn write(&mut self, table: u64, index: usize, value: u64) {
            KernelTables.write(table, index, value)
        }
        fn swap(&mut self, table: u64, index: usize, value: u64) -> u64 {
            KernelTables.swap(table, index, value)
        }
        fn alloc_table(&mut self) -> Option<u64> {
            if let Some(root) = self.root.take() {
                (0..512).for_each(|i| KernelTables.write(root, i, 0));
                return Some(root);
            }
            let table = KernelTables.alloc_table()?;
            self.others.push(table);
            Some(table)
        }
    }
    let mut mem = Tables {
        root: Some(root),
        others: Vec::new(),
    };
    let space = if layout().nx {
        AddressSpace::new(&mut mem)
    } else {
        AddressSpace::new_without_nx(&mut mem)
    }?;
    // Low addresses are the user's half. The kernel may run such a page only
    // while SMEP is off, which it is until the CPU has left these tables.
    let flags = Flags {
        user: true,
        ..Flags::READ_EXECUTE
    };
    let mapped = space.map(&mut mem, page, page, PageSize::Size4K, flags);
    if mapped.is_err() {
        free_start_up_tables(mem.others);
        return None;
    }
    for i in 256..512 {
        mem.write(root, i, KernelTables.read(layout().root, i));
    }
    Some(mem.others)
}

/// No CPU may be on them any more.
pub fn free_start_up_tables(tables: Vec<u64>) {
    for table in tables {
        let freed = frames::free(table, 0);
        debug_assert!(freed.is_ok());
    }
}

/// The cache types the kernel's page tables count on, if the CPU can set them
/// (optimal_mm::paging::PAT_VALUE).
pub fn set_cache_types() {
    if cpu::features().pat {
        // SAFETY: PAT is supported. On the boot CPU nothing mapped changes
        // meaning, as this layout is the one Limine's tables assume; another
        // CPU has used nothing but ordinary memory so far, which both have as
        // write-back.
        unsafe { cpu::write_msr(cpu::MSR_PAT, optimal_mm::paging::PAT_VALUE) };
    }
}
