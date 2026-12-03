//! The framebuffer the firmware set up (UEFI GOP or VBE), as the handoff
//! reports it.

use alloc::vec::Vec;

#[derive(Clone, Copy, Default)]
pub struct Format {
    pub bpp: u16,
    pub red: (u8, u8),
    pub green: (u8, u8),
    pub blue: (u8, u8),
}

#[derive(Clone, Copy)]
pub struct Mode {
    pub number: u32,
    pub width: u32,
    pub height: u32,
    pub pitch: u64,
    pub format: Format,
}

pub struct Display {
    pub base: u64,
    pub size: u64,
    pub current: Mode,
    pub modes: Vec<Mode>,
    pub edid: Vec<u8>,
}

/// (size, shift) of a colour mask.
pub fn mask_info(mask: u32) -> (u8, u8) {
    if mask == 0 {
        return (0, 0);
    }
    (mask.count_ones() as u8, mask.trailing_zeros() as u8)
}
