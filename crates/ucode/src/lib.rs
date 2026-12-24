//! CPU microcode logic for the Optimal kernel.
//!
//! The boot loader hands the kernel one blob: any number of Intel
//! microcode updates, as Intel publishes them, followed by any number of
//! AMD containers, as AMD publishes them. [`blob`] walks it, [`select`]
//! picks the update for one processor, and [`load`] runs the
//! load-and-verify sequence on a [`load::Processor`], which is the real
//! CPU in the kernel and a model in the tests.
//!
//! The blob is hash pinned by the loader and the CPU checks the vendor's
//! signature itself. The checks here are for a damaged or mispacked blob:
//! nothing in it may crash the kernel or send a CPU an update that is not
//! for it.
//!
//! Sources: Intel SDM Vol. 3A, "Microcode Update Facilities" (header,
//! extended signature table, checksums, loader, signature check); AMD's
//! `amd_ucode_info` tool (MIT licence: container, equivalence table and
//! patch header) and the README of AMD's microcode release (minimum base
//! levels).

#![no_std]
#![forbid(unsafe_code)]

#[cfg(test)]
extern crate std;

pub mod amd;
pub mod blob;
pub mod cpu;
pub mod intel;
pub mod load;
pub mod select;
#[cfg(test)]
mod suite;

/// The little-endian dword at `at`, if the bytes are there.
fn dword(b: &[u8], at: usize) -> Option<u32> {
    let s = b.get(at..)?.first_chunk::<4>()?;
    Some(u32::from_le_bytes(*s))
}

/// The sum of every whole dword of `b`, modulo 2^32.
fn sum(b: &[u8]) -> u32 {
    let (words, _) = b.as_chunks::<4>();
    words
        .iter()
        .fold(0, |s, w| s.wrapping_add(u32::from_le_bytes(*w)))
}
