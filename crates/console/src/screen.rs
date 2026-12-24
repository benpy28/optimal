//! The framebuffer's shape and pixel format, checked before use.

/// Bits of a pixel that hold one colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Channel {
    /// How many bits.
    pub size: u8,
    /// The lowest of them.
    pub shift: u8,
}

/// A framebuffer as the bootloader describes it. Nothing here is trusted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mode {
    pub width: u64,
    pub height: u64,
    /// Bytes from one row of pixels to the next.
    pub pitch: u64,
    pub bits_per_pixel: u16,
    pub red: Channel,
    pub green: Channel,
    pub blue: Channel,
}

/// Why a framebuffer can't be used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// Smaller than [`MIN_WIDTH`] by [`MIN_HEIGHT`].
    TooSmall,
    /// Wider or higher than [`MAX_SIDE`], or a pitch over [`MAX_PITCH`].
    TooBig,
    /// Not 15, 16, 24 or 32 bits a pixel.
    Depth,
    /// A row of pixels is longer than the distance between rows.
    Pitch,
    /// The colours are empty, too wide, overlap or lie outside the pixel.
    Channels,
}

/// 40 columns by 12 rows of text.
pub const MIN_WIDTH: u64 = 320;
pub const MIN_HEIGHT: u64 = 200;
/// Twice the longer side of an 8K screen, and then some.
pub const MAX_SIDE: u64 = 16_384;
/// Twice what the widest screen needs.
pub const MAX_PITCH: u64 = 2 * 4 * MAX_SIDE;
/// Most bytes of a pixel.
pub const MAX_PIXEL: usize = 4;

/// A colour, 8 bits each of red, green and blue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgb(pub u8, pub u8, pub u8);

/// A pixel of the framebuffer: the first [`Screen::pixel_bytes`] bytes.
pub type Pixel = [u8; MAX_PIXEL];

/// A framebuffer that can be drawn on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Screen {
    width: usize,
    height: usize,
    pitch: usize,
    pixel_bytes: usize,
    channels: [Channel; 3],
}

impl Screen {
    pub fn new(mode: &Mode) -> Result<Screen, Refused> {
        if mode.width < MIN_WIDTH || mode.height < MIN_HEIGHT {
            return Err(Refused::TooSmall);
        }
        if mode.width > MAX_SIDE || mode.height > MAX_SIDE || mode.pitch > MAX_PITCH {
            return Err(Refused::TooBig);
        }
        let pixel_bytes: usize = match mode.bits_per_pixel {
            15 | 16 => 2,
            24 => 3,
            32 => 4,
            _ => return Err(Refused::Depth),
        };
        if mode.pitch < mode.width * pixel_bytes as u64 {
            return Err(Refused::Pitch);
        }
        let channels = [mode.red, mode.green, mode.blue];
        let mut used = 0u32;
        for c in channels {
            // Up to 16 bits, though 10 is the most that is in use.
            if c.size == 0
                || c.size > 16
                || u16::from(c.size) + u16::from(c.shift) > mode.bits_per_pixel
            {
                return Err(Refused::Channels);
            }
            let bits = ((1u32 << c.size) - 1) << c.shift;
            if used & bits != 0 {
                return Err(Refused::Channels);
            }
            used |= bits;
        }
        Ok(Screen {
            width: mode.width as usize,
            height: mode.height as usize,
            pitch: mode.pitch as usize,
            pixel_bytes,
            channels,
        })
    }

    pub fn width(&self) -> usize {
        self.width
    }

    pub fn height(&self) -> usize {
        self.height
    }

    pub fn pixel_bytes(&self) -> usize {
        self.pixel_bytes
    }

    /// Bytes from the first pixel to the end of the last one. (Whatever
    /// follows the last row's pixels up to its pitch is not counted.)
    pub fn len(&self) -> usize {
        self.offset(0, self.height - 1) + self.width * self.pixel_bytes
    }

    /// Never: a screen has a least size.
    pub fn is_empty(&self) -> bool {
        false
    }

    /// Where the pixel at column `x` of row `y` starts.
    pub fn offset(&self, x: usize, y: usize) -> usize {
        y * self.pitch + x * self.pixel_bytes
    }

    /// `colour` in this screen's format.
    pub fn pixel(&self, colour: Rgb) -> Pixel {
        let mut bits = 0u32;
        for (c, value) in self.channels.iter().zip([colour.0, colour.1, colour.2]) {
            // Twice the byte over is the same shade in 16 bits, whose top
            // bits are it in any smaller number.
            let wide = u32::from(value) * 0x101;
            bits |= (wide >> (16 - c.size)) << c.shift;
        }
        bits.to_le_bytes()
    }
}
