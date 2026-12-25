//! Optimal Boot core: the parts of the bootloader that are pure logic, kept
//! free of firmware calls so they can be unit tested and fuzzed on the host.

#![no_std]
#![forbid(unsafe_code)]

// The loader runs before anything has turned SSE and AVX on. Both cryptography
// crates would look for them on the CPU at run time and use them, unless told
// not to when they are built, which .cargo/config.toml does.
#[cfg(all(
    any(target_os = "uefi", target_os = "none"),
    not(all(sha2_backend = "soft", curve25519_dalek_backend = "serial"))
))]
compile_error!("build with sha2_backend=\"soft\" and curve25519_dalek_backend=\"serial\"");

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
