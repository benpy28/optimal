//! Register access for the local APIC, the I/O APICs and the 8259 PICs.
//!
//! This module only reads and writes registers. What to write, and in
//! which order, is decided by the host-tested optimal-apic crate; see
//! `crate::irq` for the setup itself.

#![allow(
    clippy::expect_used,
    reason = "older than the rule: each is a check that stops the kernel"
)]

use optimal_apic::lapic::{self, ICR_PENDING, Ipi};
use optimal_apic::{ioapic, pic};

use super::Mmio;
use super::cpu;
use super::port::{Port, outb};

/// This CPU's local APIC, in the mode the kernel put them all in. (In xAPIC
/// mode every CPU finds its own at the same address.)
#[derive(Clone, Copy, Debug)]
pub enum Lapic {
    /// x2APIC: registers are MSRs.
    X2,
    /// xAPIC: registers are in memory.
    X { regs: Mmio },
}

impl Lapic {
    pub fn read(self, reg: u16) -> u32 {
        match self {
            Lapic::X2 => {
                let msr = lapic::x2apic_msr(reg).expect("register has no x2APIC MSR");
                cpu::read_msr(msr) as u32
            }
            Lapic::X { regs } => {
                debug_assert!(lapic::xapic_register(reg));
                regs.read32(u64::from(reg))
            }
        }
    }

    pub fn write(self, reg: u16, value: u32) {
        match self {
            Lapic::X2 => {
                let msr = lapic::x2apic_msr(reg).expect("register has no x2APIC MSR");
                // SAFETY: an x2APIC register MSR, with a value the
                // optimal-apic encoders produced for it.
                unsafe { cpu::write_msr(msr, u64::from(value)) }
            }
            Lapic::X { regs } => {
                debug_assert!(lapic::xapic_register(reg));
                // SAFETY: a local APIC register, with a value the
                // optimal-apic encoders produced for it.
                unsafe { regs.write32(u64::from(reg), value) }
            }
        }
    }

    /// A 256-bit register array (ISR, TMR or IRR) as 8 dwords.
    pub fn read_array(self, base: u16) -> [u32; 8] {
        core::array::from_fn(|i| self.read(base + 0x10 * i as u16))
    }

    pub fn id(self) -> u32 {
        lapic::id(self.read(lapic::ID), matches!(self, Lapic::X2))
    }

    /// End of interrupt: retires the highest vector in service.
    pub fn eoi(self) {
        // x2APIC requires the value 0 (anything else faults).
        self.write(lapic::EOI, 0);
    }

    /// The error status: written first, as the SDM requires, which also
    /// clears it for next time.
    pub fn esr(self) -> u32 {
        self.write(lapic::ESR, 0);
        self.read(lapic::ESR)
    }

    /// Send an IPI, after which the other CPU sees everything stored before.
    /// False if the destination does not fit xAPIC or the xAPIC never
    /// reported the IPI sent.
    pub fn send(self, ipi: Ipi) -> bool {
        match self {
            Lapic::X2 => {
                cpu::before_ipi();
                // SAFETY: the x2APIC ICR MSR, with an encoded ICR value.
                unsafe { cpu::write_msr(0x830, ipi.x2apic()) };
                true
            }
            Lapic::X { .. } => {
                let Some((high, low)) = ipi.xapic() else {
                    return false;
                };
                // Two writes, which a handler that also sends one must not
                // come between.
                let on = cpu::interrupts_disable();
                self.write(lapic::ICR_HIGH, high);
                self.write(lapic::ICR_LOW, low);
                if on {
                    cpu::interrupts_enable();
                }
                // Delivery takes a few hundred cycles; a million polls is
                // far beyond any real or emulated APIC.
                (0..1_000_000).any(|_| {
                    core::hint::spin_loop();
                    self.read(lapic::ICR_LOW) & ICR_PENDING == 0
                })
            }
        }
    }
}

/// One I/O APIC's registers, mapped uncached. Callers serialise access
/// (IOREGSEL then IOWIN is a pair).
#[derive(Clone, Copy, Debug)]
pub struct IoApicRegs {
    pub regs: Mmio,
}

impl IoApicRegs {
    pub fn read(self, reg: u8) -> u32 {
        // SAFETY: only selects what IOWIN shows.
        unsafe { self.regs.write32(ioapic::IOREGSEL, u32::from(reg)) };
        self.regs.read32(ioapic::IOWIN)
    }

    pub fn write(self, reg: u8, value: u32) {
        // SAFETY: as in read.
        unsafe { self.regs.write32(ioapic::IOREGSEL, u32::from(reg)) };
        // SAFETY: an I/O APIC register, with a value the optimal-apic
        // encoders produced for it.
        unsafe { self.regs.write32(ioapic::IOWIN, value) };
    }

    /// Redirection entry `pin` as (low, high).
    pub fn entry(self, pin: u8) -> (u32, u32) {
        let (lo, hi) = ioapic::redirection_regs(pin).expect("pin past MAX_PINS");
        (self.read(lo), self.read(hi))
    }

    /// Write `vector` to the EOI register (version 0x20 and later). The
    /// caller checked optimal_apic::eoi::IoApic::has_eoi, so the register
    /// exists and is inside the mapped page.
    pub fn eoi(self, vector: u8) {
        // SAFETY: ends interrupts the I/O APIC itself sent.
        unsafe { self.regs.write32(ioapic::EOI, u32::from(vector)) }
    }
}

// SAFETY (all four): an 8259's ports. It has no access to memory, and which
// interrupts it lets through is no matter of memory safety: every vector has
// a handler.
const MASTER_CMD: Port = unsafe { Port::new(pic::MASTER_CMD) };
// SAFETY: as above.
const MASTER_DATA: Port = unsafe { Port::new(pic::MASTER_DATA) };
// SAFETY: as above.
const SLAVE_CMD: Port = unsafe { Port::new(pic::SLAVE_CMD) };
// SAFETY: as above.
const SLAVE_DATA: Port = unsafe { Port::new(pic::SLAVE_DATA) };

/// Give a slow 8259 time between commands: a write to the POST port 0x80,
/// which nothing decodes, takes about a microsecond on the ISA bus.
fn io_wait() {
    // SAFETY: port 0x80 is the POST diagnostic port; writes are harmless.
    unsafe { outb(0x80, 0) };
}

/// Is there an 8259 at the standard ports? Masks everything on both chips
/// as a side effect (with the master's cascade line open while probing).
pub fn pic_probe() -> bool {
    // With no PIC the writes go nowhere.
    SLAVE_DATA.out8(pic::ALL_MASKED);
    MASTER_DATA.out8(pic::PROBE);
    io_wait();
    let back = MASTER_DATA.in8();
    MASTER_DATA.out8(pic::ALL_MASKED);
    back == pic::PROBE
}

/// The two mask registers, (master, slave).
pub fn pic_masks() -> (u8, u8) {
    (MASTER_DATA.in8(), SLAVE_DATA.in8())
}

/// Run a port write sequence from optimal_apic::pic.
pub fn pic_write(seq: &[(u16, u8)]) {
    for &(port, value) in seq {
        // SAFETY: the sequence comes from pic::remap_and_mask and only
        // touches the 8259 command and data ports.
        unsafe { outb(port, value) };
        io_wait();
    }
}

/// The in-service registers, (master, slave).
pub fn pic_in_service() -> (u8, u8) {
    // OCW3 selects the ISR for the next command-port read; it changes
    // nothing else.
    MASTER_CMD.out8(pic::OCW3_READ_ISR);
    SLAVE_CMD.out8(pic::OCW3_READ_ISR);
    (MASTER_CMD.in8(), SLAVE_CMD.in8())
}

/// Non-specific EOI to the slave (if asked) and the master.
pub fn pic_eoi(slave: bool) {
    // OCW2 EOI retires the highest in-service line.
    if slave {
        SLAVE_CMD.out8(pic::EOI);
    }
    MASTER_CMD.out8(pic::EOI);
}
