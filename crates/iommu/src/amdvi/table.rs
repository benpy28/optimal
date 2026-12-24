//! The device table (AMD IOMMU specification 48882, section 2.2.2): one
//! 32-byte entry per requester ID.
//!
//! Unlike on Intel, an entry with V = 0 does not block: it passes DMA
//! through untranslated. So a deny-all table has all 65,536 entries, each
//! [`blocked`].

use crate::page_field;

/// Entries in a full table, one per requester ID.
pub const ENTRIES: u64 = 1 << 16;
pub const ENTRY_BYTES: u64 = 32;
/// Bytes of a full table, physically contiguous.
pub const TABLE_BYTES: u64 = ENTRIES * ENTRY_BYTES;

/// The DMA half of an entry that refuses everything. V and TV (bits 0 and 1)
/// make the translation fields count, and IR and IW (bits 61 and 62) clear
/// allow no read and no write. Translated requests are refused too (I, bit
/// 96, clear).
///
/// The specification lets paging mode 0 (bits 11:9), with no table, do for
/// this. QEMU 10.2 ignores IR and IW in that mode and lets everything
/// through, so the entry has mode 4 and leads to `empty`, a zeroed page
/// where nothing is mapped: two refusals, of which either is enough.
/// `None` if the entry can't hold that address.
pub fn blocked(empty: u64) -> Option<[u64; 2]> {
    Some([0b11 | 4 << 9 | page_field(empty)?, 0])
}

/// The interrupt half of an entry that refuses everything: IV (bit 128)
/// makes the interrupt fields count, with IntCtl (bits 189:188) 0, which
/// aborts them, and none of the pass-through bits for NMI, INIT, ExtInt
/// and LINT set.
///
/// [`super::remap::device_half`] is for a source that may raise some.
pub const INTERRUPTS_BLOCKED: [u64; 2] = [1, 0];

/// With IV clear, interrupt messages pass unmapped. For machines whose
/// firmware does not say which ID an I/O APIC's messages carry, which would
/// be blocked too.
pub const INTERRUPTS_PASS: [u64; 2] = [0, 0];

/// In the high word of the DMA half: the unit logs none of what it refuses
/// this source (SA, bit 98).
pub const DMA_SILENT: u64 = 1 << (98 - 64);

/// In the interrupt half: nor its refused interrupts (IG, bit 133).
pub const INTERRUPTS_SILENT: u64 = 1 << (133 - 128);

/// The device table base register's value for a full table at `phys`.
/// `None` if the register can't hold it.
pub fn base_register(phys: u64) -> Option<u64> {
    // Size: 4 KiB pages, less one.
    Some(page_field(phys)? | (TABLE_BYTES / 4096 - 1))
}

/// Where the device table base register points, and how many entries the
/// table there has.
pub fn read_base_register(v: u64) -> (u64, u64) {
    let pages = (v & 0x1FF) + 1;
    (v & 0x000F_FFFF_FFFF_F000, pages * 4096 / ENTRY_BYTES)
}
