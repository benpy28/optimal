//! The physical frame allocator: one buddy allocator (optimal-mm) per zone
//! of physical memory, behind an interrupt-safe lock.
//!
//! Zones and where their metadata lives are planned by
//! `optimal_mm::zones::plan` from the usable entries of the memory map;
//! the metadata arrays are reached through the current direct map.

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    reason = "older than the rule: each is a check that stops the kernel"
)]

use core::sync::atomic::{AtomicU64, Ordering};

use optimal_mm::PAGE_SIZE;
use optimal_mm::frames::{Buddy, FrameMeta, FreeError};
use optimal_mm::zones::{self, Range, Zone};

use crate::bootinfo::{BootInfo, Kind, MAX_MAP_ENTRIES, Microcode};
use crate::sync::{IrqSpinLock, order};

/// Most zones supported. QEMU and ordinary PCs need one to three.
pub const MAX_ZONES: usize = 64;

/// Virtual address = physical address + this. Limine's HHDM offset until
/// the kernel runs on its own page tables.
static DIRECT_MAP: AtomicU64 = AtomicU64::new(0);

pub fn phys_to_virt(phys: u64) -> u64 {
    phys + DIRECT_MAP.load(Ordering::Relaxed)
}

pub fn virt_to_phys(virt: u64) -> u64 {
    virt.wrapping_sub(DIRECT_MAP.load(Ordering::Relaxed))
}

/// Is `virt` (seen through the direct map) the start of an allocated
/// single-frame block? The heap checks this before reading a slab header,
/// so a wild pointer can never make it read unmapped memory.
pub fn is_allocated_frame(virt: u64) -> bool {
    let phys = virt_to_phys(virt);
    if !phys.is_multiple_of(PAGE_SIZE) {
        return false;
    }
    let a = FRAMES.lock();
    match zones::zone_of(&a.zones[..a.count], phys) {
        Some(i) => {
            a.buddies[i]
                .as_ref()
                .unwrap()
                .allocated_order(phys / PAGE_SIZE)
                == Some(0)
        }
        None => false,
    }
}

struct Allocator {
    zones: [Zone; MAX_ZONES],
    buddies: [Option<Buddy<'static>>; MAX_ZONES],
    count: usize,
}

static FRAMES: IrqSpinLock<Allocator> = IrqSpinLock::new(
    order::FRAMES,
    Allocator {
        zones: [Zone::EMPTY; MAX_ZONES],
        buddies: [const { None }; MAX_ZONES],
        count: 0,
    },
);

pub struct Summary {
    pub zones: usize,
    pub free_bytes: u64,
    pub metadata_bytes: u64,
}

/// Bring up the allocator from the memory map. Call once, after the boot
/// info is captured, while Limine's HHDM is still the direct map.
pub fn init(info: &BootInfo) -> Summary {
    DIRECT_MAP.store(info.hhdm, Ordering::Relaxed);
    let mut usable_buf = [Range::EMPTY; MAX_MAP_ENTRIES];
    let mut later_buf = [Range::EMPTY; MAX_MAP_ENTRIES];
    let usable = ranges_of(info, |k| k == Kind::Usable, &mut usable_buf);
    // Zones also cover ACPI reclaimable memory, so it can join the
    // allocators once the tables are copied out (`reclaim_acpi_memory`).
    let later = ranges_of(info, is_later, &mut later_buf);

    let mut a = FRAMES.lock();
    assert!(a.count == 0, "frame allocator initialised twice");
    let count = match zones::plan(usable, later, super::LOW_MEMORY_END, &mut a.zones) {
        Ok(c) => c,
        Err(e) => panic!("can't plan physical memory zones: {e:?}"),
    };
    a.count = count;
    let mut metadata_bytes = 0;
    for i in 0..count {
        let z = a.zones[i];
        let ptr = phys_to_virt(z.meta.start) as *mut FrameMeta;
        // SAFETY: the planner carved [meta.start, meta.end) out of usable
        // RAM that nothing else owns, it is mapped by the direct map, it is
        // big enough for `frames` entries, and FrameMeta's alignment (4)
        // divides the page-aligned start. Each entry is written before the
        // slice is formed, so no invalid value is ever read.
        let meta = unsafe {
            core::slice::from_raw_parts_mut(
                ptr.cast::<core::mem::MaybeUninit<FrameMeta>>(),
                z.frames as usize,
            )
        };
        for m in &mut *meta {
            m.write(FrameMeta::RESERVED);
        }
        // SAFETY: every entry was just written.
        let meta = unsafe { meta.assume_init_mut() };
        a.buddies[i] = Some(Buddy::new(meta, z.base_frame));
        metadata_bytes += z.meta.len();
    }
    let zones_copy = a.zones;
    zones::free_ranges(usable, super::LOW_MEMORY_END, &zones_copy[..count], |r| {
        let i =
            zones::zone_of(&zones_copy[..count], r.start).expect("free range outside every zone");
        let b = a.buddies[i].as_mut().unwrap();
        let frames = (r.end - r.start) / PAGE_SIZE;
        let added = b.add_range(r.start / PAGE_SIZE, frames);
        assert_eq!(added, frames, "usable memory added twice");
    });
    let free_bytes = a.free_frames() * PAGE_SIZE;
    Summary {
        zones: count,
        free_bytes,
        metadata_bytes,
    }
}

/// Memory that joins the allocators after boot: the bootloader's, and ACPI
/// tables' once they are copied.
fn is_later(k: Kind) -> bool {
    matches!(k, Kind::BootloaderReclaimable | Kind::AcpiReclaimable)
}

/// The map entries whose kind passes `want`, as ranges, in map order.
fn ranges_of<'a>(
    info: &BootInfo,
    want: impl Fn(Kind) -> bool,
    buf: &'a mut [Range; MAX_MAP_ENTRIES],
) -> &'a [Range] {
    let mut n = 0;
    for e in info.memory_map().iter().filter(|e| want(e.kind)) {
        buf[n] = Range {
            start: e.base,
            end: e.base.saturating_add(e.len),
        };
        n += 1;
    }
    &buf[..n]
}

/// The direct map moved (the kernel switched to its own page tables): reach
/// every zone's metadata through the new one.
pub fn move_direct_map(new_offset: u64) {
    let mut a = FRAMES.lock();
    DIRECT_MAP.store(new_offset, Ordering::Relaxed);
    for i in 0..a.count {
        let z = a.zones[i];
        let ptr = phys_to_virt(z.meta.start) as *mut FrameMeta;
        // SAFETY: the same physical metadata, now seen through the new direct
        // map; the old view is dropped by `relocate` and never used again.
        let meta = unsafe { core::slice::from_raw_parts_mut(ptr, z.frames as usize) };
        a.buddies[i].as_mut().unwrap().relocate(meta);
    }
}

/// Hand the bootloader's reclaimable memory to the allocators, except the
/// CPU microcode module, which Limine may have put there. Call once,
/// after `move_direct_map`, when nothing reads Limine's responses, page
/// tables or stack any more. Returns the bytes added.
pub fn reclaim_bootloader_memory(info: &BootInfo) -> u64 {
    let keep = match info.microcode {
        Microcode::At { phys, len } => Some((phys, phys + len)),
        _ => None,
    };
    reclaim(info, Kind::BootloaderReclaimable, keep)
}

/// Hand ACPI reclaimable memory to the allocators, except the pages of
/// `keep` (physical [start, end), rounded out to pages): firmware that puts
/// something the OS must leave in place (the FACS) in reclaimable memory
/// keeps it. Call once, after every table is copied out and nothing reads
/// firmware memory through the ACPI reader any more. Returns the bytes added.
pub fn reclaim_acpi_memory(info: &BootInfo, keep: Option<(u64, u64)>) -> u64 {
    reclaim(info, Kind::AcpiReclaimable, keep)
}

fn reclaim(info: &BootInfo, kind: Kind, keep: Option<(u64, u64)>) -> u64 {
    let mut later_buf = [Range::EMPTY; MAX_MAP_ENTRIES];
    let later = ranges_of(info, |k| k == kind, &mut later_buf);
    let keep = keep.map(|(s, e)| Range {
        start: s & !(PAGE_SIZE - 1),
        end: e.next_multiple_of(PAGE_SIZE),
    });
    let mut a = FRAMES.lock();
    let count = a.count;
    let zones_copy = a.zones;
    let mut added = 0;
    let mut add = |r: Range| {
        if r.is_empty() {
            return;
        }
        let i = zones::zone_of(&zones_copy[..count], r.start)
            .expect("reclaimable memory outside every zone");
        let frames = (r.end - r.start) / PAGE_SIZE;
        let n = a.buddies[i]
            .as_mut()
            .unwrap()
            .add_range(r.start / PAGE_SIZE, frames);
        assert_eq!(n, frames, "reclaimable memory added twice");
        added += n * PAGE_SIZE;
    };
    zones::later_ranges(later, super::LOW_MEMORY_END, |r| match keep {
        Some(k) if k.start < r.end && r.start < k.end => {
            add(Range {
                start: r.start,
                end: k.start.max(r.start),
            });
            add(Range {
                start: k.end.min(r.end),
                end: r.end,
            });
        }
        _ => add(r),
    });
    added
}

impl Allocator {
    fn free_frames(&self) -> u64 {
        self.buddies[..self.count]
            .iter()
            .map(|b| b.as_ref().unwrap().free_frames())
            .sum()
    }
}

/// Allocate 2^order contiguous frames, aligned to their size. Returns the
/// physical address of the first. Lowest zone first.
pub fn alloc(order: usize) -> Option<u64> {
    #[cfg(feature = "ktest")]
    if fault::should_fail() {
        return None;
    }
    let mut a = FRAMES.lock();
    let count = a.count;
    a.buddies[..count]
        .iter_mut()
        .find_map(|b| b.as_mut().unwrap().alloc(order))
        .map(|f| f * PAGE_SIZE)
}

/// Free a block from `alloc(order)`. A bad free (double free, wrong order,
/// not a block start, unknown memory) is refused and changes nothing.
pub fn free(phys: u64, order: usize) -> Result<(), FreeError> {
    if !phys.is_multiple_of(PAGE_SIZE) {
        return Err(FreeError::NotAllocated);
    }
    let mut a = FRAMES.lock();
    let count = a.count;
    let i = zones::zone_of(&a.zones[..count], phys).ok_or(FreeError::OutOfZone)?;
    a.buddies[i].as_mut().unwrap().free(phys / PAGE_SIZE, order)
}

pub fn free_bytes() -> u64 {
    FRAMES.lock().free_frames() * PAGE_SIZE
}

/// Check every zone's invariants (tests and debugging).
#[cfg(feature = "ktest")]
pub fn check() -> Result<(), &'static str> {
    let a = FRAMES.lock();
    for b in &a.buddies[..a.count] {
        b.as_ref().unwrap().check()?;
    }
    Ok(())
}

/// The largest order with a free block in any zone (tests).
#[cfg(feature = "ktest")]
pub fn largest_free_order() -> Option<usize> {
    let a = FRAMES.lock();
    (0..=optimal_mm::frames::MAX_ORDER).rev().find(|&o| {
        a.buddies[..a.count]
            .iter()
            .any(|b| b.as_ref().unwrap().free_blocks(o) > 0)
    })
}

/// The planned zones (tests and diagnostics).
#[cfg(feature = "ktest")]
pub fn zones() -> ([Zone; MAX_ZONES], usize) {
    let a = FRAMES.lock();
    (a.zones, a.count)
}

/// Fault injection for kernel tests: make every Nth frame allocation fail.
/// Only in test builds; a normal kernel has no such hook.
#[cfg(feature = "ktest")]
pub mod fault {
    use core::sync::atomic::{AtomicU64, Ordering};

    static EVERY: AtomicU64 = AtomicU64::new(0);
    static COUNT: AtomicU64 = AtomicU64::new(0);

    /// Fail every `n`th allocation from now on (1 = all of them); 0 turns
    /// injection off.
    pub fn fail_every(n: u64) {
        COUNT.store(0, Ordering::SeqCst);
        EVERY.store(n, Ordering::SeqCst);
    }

    pub(super) fn should_fail() -> bool {
        let n = EVERY.load(Ordering::SeqCst);
        n != 0 && (COUNT.fetch_add(1, Ordering::SeqCst) + 1).is_multiple_of(n)
    }
}
