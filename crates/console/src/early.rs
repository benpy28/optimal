//! Text printed before the log has memory, kept to go first in it.

pub struct Early<const N: usize> {
    bytes: [u8; N],
    len: usize,
    lost: usize,
}

impl<const N: usize> Early<N> {
    pub const fn new() -> Self {
        Early {
            bytes: [0; N],
            len: 0,
            lost: 0,
        }
    }

    /// Keep `text`, or as much of it as fits. Once some was lost nothing more
    /// is kept, so what is kept has no gap.
    pub fn push(&mut self, text: &str) {
        let room = if self.lost == 0 { N - self.len } else { 0 };
        let kept = text.floor_char_boundary(room);
        self.bytes[self.len..self.len + kept].copy_from_slice(&text.as_bytes()[..kept]);
        self.len += kept;
        self.lost += text.len() - kept;
    }

    pub fn text(&self) -> &str {
        // Only whole characters are kept, so this can't fail.
        core::str::from_utf8(&self.bytes[..self.len]).unwrap_or("")
    }

    /// How many bytes were not kept.
    pub fn lost(&self) -> usize {
        self.lost
    }
}

impl<const N: usize> Default for Early<N> {
    fn default() -> Self {
        Self::new()
    }
}
