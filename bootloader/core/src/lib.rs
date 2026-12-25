//! Optimal Boot core: the parts of the bootloader that are pure logic, kept
//! free of firmware calls so they can be unit tested and fuzzed on the host.

#![no_std]
#![forbid(unsafe_code)]

pub mod acpi;
pub mod bootstate;
pub mod config;
pub mod crc32;
pub mod devpath;
pub mod disk;
pub mod e820;
pub mod elf;
pub mod eltorito;
pub mod fat;
pub mod floorvar;
#[cfg(test)]
pub mod fuzzkit;
pub mod kaslr;
pub mod legacy;
pub mod memmap;
pub mod mp;
pub mod paging;
pub mod part;
pub mod protocol;
pub mod rng;
pub mod scan;
pub mod sig;
pub mod svn;
pub mod tcg;
#[cfg(test)]
pub mod testrng;
pub mod time;
pub mod tpmnv;
pub mod tsccal;
