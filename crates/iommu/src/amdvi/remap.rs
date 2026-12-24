//! Interrupt remapping tables (AMD IOMMU specification 34434 rev 1.20,
//! section 3.2.5; the current one is 48882): 4-byte entries, which an
//! interrupt message names by the low 11 bits of its data: its vector and
//! delivery mode.
//!
//! The kernel gives each source a table of its own with one entry for each
//! vector, and lets a message through under its own vector only. So a
//! message is the same whether it is remapped or not, an I/O APIC's EOI
//! still finds its pin by the vector, and a table only holds what its
//! source was given. Messages of any other delivery mode are past the end.

use crate::interrupt::{Deliver, Interrupt};
use crate::mem::Memory;

/// Entries in a table: one per vector.
pub const ORDER: u8 = 8;

/// The interrupt half of a device table entry (bits 255:128) that sends the
/// source's interrupts through the table at `phys`, and with `nmi` lets its
/// NMIs pass, which no table entry can. `None` if the entry can't hold the
/// address.
pub fn device_half(phys: u64, nmi: bool) -> Option<[u64; 2]> {
    if phys & !0x000F_FFFF_FFFF_FF80 != 0 {
        return None;
    }
    // IV (128), the table's length as a power of two (132:129), its address
    // (179:134), NMIPass (186), and IntCtl (189:188) 2: remap.
    Some([
        1 | u64::from(ORDER) << 1 | phys | u64::from(nmi) << 58 | 2 << 60,
        0,
    ])
}

/// The table such a half leads to, if it leads to one.
pub fn table_of(half: [u64; 2]) -> Option<u64> {
    (half[0] & 1 != 0 && half[0] >> 60 & 3 == 2).then_some(half[0] & 0x000F_FFFF_FFFF_FFC0)
}

/// The entry that lets a source raise `i`, and the vector it is for.
/// `None` for an NMI ([`device_half`]), a CPU exception's vector, or an APIC
/// ID past 8 bits (32-bit ones need a feature this kernel does not use).
pub fn entry(i: Interrupt) -> Option<(u8, u32)> {
    if i.deliver == Deliver::Nmi {
        return None;
    }
    let (vector, _) = i.vector()?;
    // RemapEn (bit 0); interrupt type (4:2) 0, fixed; physical destination
    // (DM, bit 6). RqEoi (bit 5) for level-triggered pins: the CPU's EOI is
    // to go out to the I/O APICs, where it finds the pin by its vector,
    // which is the same on both sides here.
    let e = 1 | u32::from(i.level) << 5 | u32::from(i.short_id()?) << 8 | u32::from(vector) << 16;
    Some((vector, e))
}

/// Set the entry for `vector` in the table at `phys`; 0 blocks it. Two
/// entries share each word of memory; the other one keeps its value.
pub fn set(mem: &mut impl Memory, phys: u64, vector: u8, entry: u32) {
    let at = phys + 8 * u64::from(vector / 2);
    let shift = 32 * u32::from(vector % 2);
    let other = mem.read(at) & !(0xFFFF_FFFF << shift);
    mem.write(at, other | u64::from(entry) << shift);
}

/// The entry for `vector`.
pub fn get(mem: &impl Memory, phys: u64, vector: u8) -> u32 {
    let word = mem.read(phys + 8 * u64::from(vector / 2));
    (word >> (32 * u32::from(vector % 2))) as u32
}
