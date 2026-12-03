//! The handoff to the kernel, shared by the UEFI loader (loader/) and the
//! BIOS stage (bios/): everything from a verified kernel file to the jump.
//!
//! The ELF load with KASLR, the kernel's Limine requests, the memory map,
//! the page tables, the responses, interrupt controller and IOMMU state,
//! the MP request and the trampoline do not depend on the firmware, so they
//! live here once. What does (allocating pages, the firmware's memory map,
//! leaving the firmware, the framebuffer, the firmware's tables) comes in
//! through `sys::Services` and the `finish::Firmware` trait.

#![no_std]

extern crate alloc;

pub mod display;
pub mod finish;
pub mod hw;
pub mod mem;
pub mod mp;
pub mod platform;
pub mod sys;
pub mod trampoline;
