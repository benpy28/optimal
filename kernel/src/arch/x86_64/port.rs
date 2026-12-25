//! x86 I/O port access.

use core::arch::asm;

/// # Safety
/// Writing to an I/O port can reconfigure hardware; the caller must know what
/// device lives at `port` and that the write is valid for it.
#[inline]
pub unsafe fn outb(port: u16, value: u8) {
    // SAFETY: the caller guarantees the port write is valid.
    unsafe {
        asm!("out dx, al", in("dx") port, in("al") value, options(nomem, nostack, preserves_flags))
    };
}

/// # Safety
/// Reading some I/O ports has side effects (for example clearing a status
/// flag); the caller must know the read is valid for the device at `port`.
#[inline]
pub unsafe fn inb(port: u16) -> u8 {
    let value: u8;
    // SAFETY: the caller guarantees the port read is valid.
    unsafe {
        asm!("in al, dx", out("al") value, in("dx") port, options(nomem, nostack, preserves_flags))
    };
    value
}

/// # Safety
/// As for [`inb`].
#[inline]
pub unsafe fn inl(port: u16) -> u32 {
    let value: u32;
    // SAFETY: the caller guarantees the port read is valid.
    unsafe {
        asm!("in eax, dx", out("eax") value, in("dx") port, options(nomem, nostack, preserves_flags))
    };
    value
}

/// # Safety
/// As for [`outb`].
#[inline]
pub unsafe fn outw(port: u16, value: u16) {
    // SAFETY: the caller guarantees the port write is valid.
    unsafe {
        asm!("out dx, ax", in("dx") port, in("ax") value, options(nomem, nostack, preserves_flags))
    };
}

/// # Safety
/// As for [`outb`].
#[inline]
pub unsafe fn outl(port: u16, value: u32) {
    // SAFETY: the caller guarantees the port write is valid.
    unsafe {
        asm!("out dx, eax", in("dx") port, in("eax") value, options(nomem, nostack, preserves_flags))
    };
}

/// A port that any code may read and write: no access of it can break memory
/// safety.
#[derive(Clone, Copy)]
pub struct Port(u16);

impl Port {
    /// # Safety
    /// No read or write of `port`, whatever the value, makes a device touch
    /// memory or turns off something memory safety rests on.
    pub const unsafe fn new(port: u16) -> Port {
        Port(port)
    }
    #[inline]
    pub fn out8(self, value: u8) {
        // SAFETY: `new`'s contract.
        unsafe { outb(self.0, value) }
    }
    #[inline]
    pub fn in8(self) -> u8 {
        // SAFETY: `new`'s contract.
        unsafe { inb(self.0) }
    }
}
