//! The few firmware services the shared code needs at any time: printing,
//! pages and a short wait. Each loader registers its own once, at start.

use core::fmt;
use core::sync::atomic::{AtomicPtr, Ordering};

/// What a block of pages holds, for the firmware's own bookkeeping (UEFI
/// loader code or data; on BIOS both are bootloader-reclaimable).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Use {
    Code,
    Data,
}

pub struct Services {
    /// Writes to the loader's console. Must work after the firmware is left.
    pub print: fn(fmt::Arguments),
    /// Zeroed, identity-mapped pages, ending at or below `max` when given
    /// (`max` is the highest address the last byte may have).
    pub alloc: fn(pages: u64, max: Option<u64>, what: Use) -> Option<u64>,
    /// Pages at exactly `addr` (not zeroed).
    pub alloc_at: fn(addr: u64, pages: u64) -> bool,
    /// `pages` pages aligned to `align` (a power of two), anywhere.
    pub alloc_aligned: fn(pages: u64, align: u64) -> Option<u64>,
    /// Gives pages back (may do nothing).
    pub free: fn(addr: u64, pages: u64),
    /// Waits about `us` microseconds using the firmware; false when the
    /// firmware can no longer do that.
    pub stall_us: fn(us: u32) -> bool,
}

static SERVICES: AtomicPtr<Services> = AtomicPtr::new(core::ptr::null_mut());

/// Registers the loader's services. Call once, before anything else here.
pub fn init(s: &'static Services) {
    SERVICES.store(s as *const Services as *mut Services, Ordering::Release);
}

fn get() -> &'static Services {
    let p = SERVICES.load(Ordering::Acquire);
    assert!(
        !p.is_null(),
        "optimal-boot-handoff: sys::init was not called"
    );
    // SAFETY: only ever set from a &'static Services.
    unsafe { &*p }
}

pub fn print(args: fmt::Arguments) {
    (get().print)(args)
}
pub fn alloc(pages: u64, max: Option<u64>, what: Use) -> Option<u64> {
    (get().alloc)(pages, max, what)
}
pub fn alloc_at(addr: u64, pages: u64) -> bool {
    (get().alloc_at)(addr, pages)
}
pub fn alloc_aligned(pages: u64, align: u64) -> Option<u64> {
    (get().alloc_aligned)(pages, align)
}
pub fn free(addr: u64, pages: u64) {
    (get().free)(addr, pages)
}
pub fn stall_us(us: u32) -> bool {
    (get().stall_us)(us)
}

#[macro_export]
macro_rules! println {
    () => ($crate::sys::print(format_args!("\n")));
    ($($arg:tt)*) => ($crate::sys::print(format_args!("{}\n", format_args!($($arg)*))));
}
