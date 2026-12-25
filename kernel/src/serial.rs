//! COM1 serial port (16550 UART). The kernel's first voice: it works before
//! memory management, interrupts or graphics exist, and QEMU and CI read it.

use core::fmt::{self, Write};

use crate::arch::port::Port;

/// COM1's registers. (SAFETY: a UART has no access to memory. Its interrupt,
/// if its enable register turns it on, has a handler like every other.)
const fn com1(register: u16) -> Port {
    assert!(register < 8);
    // SAFETY: as above.
    unsafe { Port::new(0x3F8 + register) }
}
const DATA: Port = com1(0);
const LINE_STATUS: Port = com1(5);

/// Set COM1 to 115200 baud, 8 data bits, no parity, 1 stop bit.
pub fn init() {
    com1(1).out8(0x00); // interrupts off
    com1(3).out8(0x80); // enable divisor latch
    com1(0).out8(0x01); // divisor 1 = 115200 baud (low byte)
    com1(1).out8(0x00); //                     (high byte)
    com1(3).out8(0x03); // 8N1, latch off
    com1(2).out8(0xC7); // FIFO on, cleared, 14-byte threshold
    com1(4).out8(0x03); // DTR + RTS
}

/// Wait until everything written has left the port, its last stop bit too.
/// Bounded, as in [`write_byte`].
pub fn drain() {
    let mut spins = 0u32;
    // Bit 6: transmitter empty. (A read clears only error bits, which the
    // kernel does not use.)
    while LINE_STATUS.in8() & 0x40 == 0 && spins < 1_000_000 {
        core::hint::spin_loop();
        spins += 1;
    }
}

pub fn write_byte(byte: u8) {
    // Bounded wait: with no UART present (some real PCs), give up rather
    // than hang the kernel forever.
    let mut spins = 0u32;
    while LINE_STATUS.in8() & 0x20 == 0 && spins < 100_000 {
        core::hint::spin_loop();
        spins += 1;
    }
    DATA.out8(byte);
}

pub struct Serial;

impl Write for Serial {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for byte in s.bytes() {
            if byte == b'\n' {
                write_byte(b'\r');
            }
            write_byte(byte);
        }
        Ok(())
    }
}
