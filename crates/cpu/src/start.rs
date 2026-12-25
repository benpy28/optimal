//! Starting the other CPUs (Intel SDM Vol. 3A 9.4.4, "MP Initialization
//! Example"): which ones, from what page, and how far each has got.
//!
//! One after the other, each is sent an INIT and then a start-up IPI, which
//! makes it run the page at `vector << 12`, below 1 MiB, in real mode. The
//! code there takes it to long mode and the kernel's code.

use alloc::vec::Vec;

use optimal_acpi::madt;

use crate::atomic::{AtomicU32, Ordering};
use crate::const_unless_loom;

const PAGE: u64 = 4096;

/// How long after an INIT the start-up IPI may come (SDM: 10 ms).
pub const INIT_NS: u64 = 10_000_000;
/// How long a CPU has to begin before a second start-up IPI goes out (SDM:
/// 200 us). One that has begun ignores it.
pub const AGAIN_NS: u64 = 200_000;
/// How long a CPU has to get from the start-up IPI to the kernel's code. It
/// takes well under a millisecond, but a virtual CPU may have to wait for a
/// busy host.
pub const ENTER_NS: u64 = 1_000_000_000;
/// How long it then has to set itself up.
pub const SETUP_NS: u64 = 10_000_000_000;

/// A CPU to start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub apic_id: u32,
    /// The ACPI processor UID.
    pub uid: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Choice {
    /// In the order of the MADT, which lists the first thread of every core
    /// before the others.
    pub start: Vec<Candidate>,
    /// Enabled CPUs whose APIC ID can't be named in the APICs' mode.
    pub unreachable: Vec<u32>,
}

/// The CPUs to start: every enabled one but the boot CPU, once each (a CPU
/// may have both a local APIC and a local x2APIC entry). In xAPIC mode an ID
/// has 8 bits and 255 means everyone; in x2APIC mode all ones does.
pub fn choose(cpus: &[madt::Cpu], boot: u32, x2apic: bool) -> Choice {
    let mut choice = Choice::default();
    let everyone = if x2apic { u32::MAX } else { 0xFF };
    for c in cpus.iter().filter(|c| c.enabled && c.apic_id != boot) {
        if c.apic_id >= everyone {
            if !choice.unreachable.contains(&c.apic_id) {
                choice.unreachable.push(c.apic_id);
            }
        } else if !choice.start.iter().any(|s| s.apic_id == c.apic_id) {
            choice.start.push(Candidate {
                apic_id: c.apic_id,
                uid: c.uid,
            });
        }
    }
    choice
}

/// Two whole pages of usable memory below 640 KiB: one for the start-up code
/// and one for the top-level page table it uses, which CR3 can only name
/// below 4 GiB before long mode. From 64 KiB up if there are any, because
/// some firmware writes below that after hand-over.
pub fn low_pages(usable: impl Fn(u64, u64) -> bool) -> Option<[u64; 2]> {
    let mut free = (0x10..0xA0)
        .chain(1..0x10)
        .map(|n| n * PAGE)
        .filter(|&p| usable(p, p + PAGE));
    Some([free.next()?, free.next()?])
}

/// The start-up IPI's vector for the page at `page`.
pub const fn vector(page: u64) -> u8 {
    (page / PAGE) as u8
}

/// How far a CPU has got.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    /// Not sent for yet.
    Off,
    /// The start-up IPI is on its way, or the CPU on the start-up page.
    Called,
    /// In the kernel, on its own stack and tables: it answers interrupts it
    /// is sent, and the start-up page is no longer in use.
    Entered,
    /// Part of the system.
    Online,
    /// It was too late for the start-up page. If it still comes, it stops.
    GivenUp,
    /// It stopped itself, or was too late for the rest.
    Refused,
}

/// A CPU's [`Stage`], which it and the boot CPU both move on. Whoever is first
/// decides, so a CPU that was given up never joins in.
#[derive(Debug)]
pub struct Progress(AtomicU32);

impl Progress {
    const_unless_loom! {
        pub const fn new(stage: Stage) -> Progress {
            Progress(AtomicU32::new(stage as u32))
        }
    }

    pub fn stage(&self) -> Stage {
        match self.0.load(Ordering::Acquire) {
            0 => Stage::Off,
            1 => Stage::Called,
            2 => Stage::Entered,
            3 => Stage::Online,
            4 => Stage::GivenUp,
            _ => Stage::Refused,
        }
    }

    /// Whether the CPU was there to move on: false if the other side moved it
    /// first.
    pub fn go(&self, from: Stage, to: Stage) -> bool {
        self.0
            .compare_exchange(from as u32, to as u32, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    /// Whether it runs the kernel's code and takes its interrupts.
    pub fn running(&self) -> bool {
        matches!(self.stage(), Stage::Entered | Stage::Online)
    }
}
