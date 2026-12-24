//! Test builds only: leave the IOMMU on, the way firmware with DMA
//! protection of its own may, right before the kernel looks for it. The
//! firmware QEMU runs never does. From the kernel command line:
//!
//! - `iommudirt=legacy` or `scalable` (Intel): on, in that mode, with its
//!   queue in use. QEMU's edu device reaches all RAM, nothing else does.
//! - `iommudirt=remap` (Intel): as `legacy`, with interrupt remapping on
//!   too, and a table that blocks everything.
//! - `iommudirt=table` (AMD): on, and the same in its device table, which
//!   counts as reserved memory.
//! - `iommudirt=small` (AMD): on, with a table for bus 0 only whose entries
//!   are not valid, which lets every device there reach everything.
//! - `iommudirt=lost` (AMD): as `small`, but with a full table, in memory
//!   that is the kernel's.
//! - `iommudirt=parts` (AMD): as `table`, with a control bit on that the
//!   kernel does not know.
//!
//! The edu device then does a DMA through it, which has to arrive. With
//! `table` QEMU's unit then has that page cached (it caches nothing for
//! entries that are not valid, and Intel's forgets everything by itself
//! when it gets a new root table), so the kernel must make it forget.

use alloc::vec::Vec;

use optimal_acpi::dmar::Units;
use optimal_acpi::ivrs::Ivrs;
use optimal_iommu::amdvi;
use optimal_iommu::mem::{Memory, Range};
use optimal_iommu::vtd::table::Mode;
use optimal_mm::PAGE_SIZE;

use super::memory::Pages;
use super::{Allowed, Unit, amd, edu, intel};
use crate::bootinfo::BootInfo;
use crate::sync::Once;

static KEPT: Once<u64> = Once::new();

/// Where the device table is that counts as reserved memory.
pub fn kept_table() -> Option<u64> {
    KEPT.get().copied()
}

/// The edu device, allowed to reach all RAM.
fn edu_everywhere(info: &BootInfo) -> Allowed {
    let ram = info.memory_map().iter().filter(|e| e.kind.is_ram());
    edu::first(Vec::from([Range {
        first: 0,
        last: ram.map(|e| e.base + e.len).max().unwrap() - 1,
        write: true,
    }]))
}

pub fn apply(info: &BootInfo, word: &str) {
    let Ok(acpi) = crate::acpi::get() else {
        panic!("iommudirt: no ACPI");
    };
    let mut warnings = Vec::new();
    let w = &mut warnings;
    match word {
        "legacy" | "scalable" | "remap" => {
            let t = acpi.table(b"DMAR").expect("iommudirt: no DMAR");
            let d = &Units::parse(&t.bytes).unwrap().drhds[0];
            let unit: Unit = super::vtd_unit(info, d.segment, d.base, d.len, w);
            let mut edu = edu_everywhere(info);
            let mode = match word {
                "scalable" => Mode::Scalable,
                _ => Mode::Legacy,
            };
            let mut live =
                intel::turn_on_in(&unit, core::slice::from_mut(&mut edu), Some(mode)).unwrap();
            if word == "remap" {
                live.remap(Some(&[]), super::remap::x2apic()).unwrap();
            }
            assert_eq!(edu.refused, None);
        }
        "table" | "small" | "lost" | "parts" => {
            let t = acpi.table(b"IVRS").expect("iommudirt: no IVRS");
            let u = &Ivrs::parse(&t.bytes).unwrap().units[0];
            let unit: Unit = super::amdvi_unit(info, u.segment, u.base, u.flags, w);
            let mut edu = [edu_everywhere(info)];
            let tables = amd::tables(&mut edu, Some(&[])).unwrap();
            let table = match word {
                "table" | "parts" => {
                    amdvi::table::read_base_register(tables.base_register().unwrap()).0
                }
                // All zeroes: V is clear in every entry.
                _ => Pages.large_page().unwrap(),
            };
            if word != "lost" {
                KEPT.set(table);
            }
            let mut base = amdvi::table::base_register(table).unwrap();
            if word == "small" {
                // 256 entries of 32 bytes are 2 pages, written as 1.
                base = base & !0x1FF | 1;
            }
            amd::turn_on(info, &unit, base, tables, Some(&[]), w).unwrap();
            if word == "parts" {
                let regs = unit.state.unwrap().0;
                let on = regs.read64(amdvi::CONTROL) | 1 << 34;
                regs.write64(amdvi::CONTROL, on);
                assert_eq!(
                    regs.read64(amdvi::CONTROL),
                    on,
                    "iommudirt: parts did not take"
                );
            }
        }
        _ => panic!("iommudirt: unknown word {word}"),
    }
    assert_eq!(warnings.len(), 0);
    super::domains::forget();
    let page = edu::reach_through_firmware_tables();
    crate::println!(
        "iommudirt: applied: {word}; edu wrote {page:#x}, {} bytes",
        PAGE_SIZE / 16
    );
}
