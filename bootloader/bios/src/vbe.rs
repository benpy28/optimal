//! The framebuffer on BIOS: VBE (VESA BIOS Extensions 3.0) through INT 10h.
//! 4F00h lists the modes, 4F01h describes each, 4F15h reads the display's
//! EDID, and 4F02h sets the chosen one with its linear framebuffer.

use crate::bios::{self, Regs};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use optimal_boot_core::legacy::{self, VbeMode};
use optimal_boot_handoff::display::{Display, Format, Mode};

const OK: u32 = 0x004f;

/// A graphics mode was set (so a later fatal error must go back to text).
static GRAPHICS: AtomicBool = AtomicBool::new(false);

fn call(eax: u32, ebx: u32, ecx: u32, buf: u64) -> bool {
    let (es, di) = bios::seg_off(buf);
    let r = bios::int(
        0x10,
        Regs {
            eax,
            ebx,
            ecx,
            edi: di as u32,
            es,
            ..Default::default()
        },
    );
    r.eax & 0xffff == OK
}

fn read<const N: usize>(addr: u64) -> [u8; N] {
    // SAFETY: below 1 MiB (the thunk's buffer or BIOS memory a far pointer
    // named), identity mapped.
    unsafe { core::ptr::read_volatile(addr as *const [u8; N]) }
}

fn to_mode(m: &VbeMode) -> Mode {
    Mode {
        number: m.number as u32,
        width: m.width as u32,
        height: m.height as u32,
        pitch: m.pitch as u64,
        format: Format {
            bpp: m.bpp as u16,
            red: (m.red.0, m.red.1),
            green: (m.green.0, m.green.1),
            blue: (m.blue.0, m.blue.1),
        },
    }
}

/// Sets a graphics mode with a linear framebuffer (`want` if offered) and
/// describes it, or None with the screen left in text mode.
pub fn setup(want: Option<(u32, u32)>) -> Option<Display> {
    let buf = bios::low_buf();
    let info = buf + 512;
    // VbeInfoBlock: "VBE2" asks for the VBE 2.0+ fields.
    // SAFETY: the thunk's 1 KiB buffer is ours.
    unsafe { core::ptr::write_volatile(buf as *mut [u8; 4], *b"VBE2") };
    if !call(0x4f00, 0, 0, buf) {
        return None;
    }
    let vib: [u8; 512] = read(buf);
    if &vib[..4] != b"VESA" {
        return None;
    }
    let version = u16::from_le_bytes([vib[4], vib[5]]);
    let list = {
        let off = u16::from_le_bytes([vib[14], vib[15]]) as u64;
        let seg = u16::from_le_bytes([vib[16], vib[17]]) as u64;
        (seg << 4) + off
    };
    // The list may live in the info block itself: copy it out first.
    let mut numbers = Vec::new();
    for i in 0..256u64 {
        let a = list + 2 * i;
        if a + 2 > 0x10_0000 {
            break;
        }
        let n = u16::from_le_bytes(read::<2>(a));
        if n == 0xffff {
            break;
        }
        numbers.push(n);
    }
    let mut modes: Vec<VbeMode> = Vec::new();
    for n in numbers {
        if call(0x4f01, 0, n as u32, info)
            && let Some(m) = legacy::vbe_mode(n, &read::<256>(info), version >= 0x300)
        {
            modes.push(m);
        }
    }
    let mut edid = Vec::new();
    if call(0x4f15, 1, 0, buf) {
        edid.extend_from_slice(&read::<128>(buf));
    }
    let i = legacy::vbe_choose(&modes, want, legacy::edid_preferred(&edid))?;
    let m = modes[i];
    // Bit 14: use the linear framebuffer.
    if !call(0x4f02, m.number as u32 | 1 << 14, 0, buf) {
        return None;
    }
    GRAPHICS.store(true, Ordering::Relaxed);
    crate::console::vga_off();
    Some(Display {
        base: m.base as u64,
        size: m.pitch as u64 * m.height as u64,
        current: to_mode(&m),
        modes: modes.iter().map(to_mode).collect(),
        edid,
    })
}

/// Back to 80x25 text (INT 10h AH=00h, mode 3) if a graphics mode was set,
/// so a fatal error before the handoff is seen on the screen too.
pub fn text_mode() {
    if GRAPHICS.swap(false, Ordering::Relaxed) {
        bios::int(
            0x10,
            Regs {
                eax: 0x0003,
                ..Default::default()
            },
        );
        crate::console::init();
    }
}
