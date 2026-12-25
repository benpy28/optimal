//! BLAKE2b with a 64-byte output and no key (RFC 7693).

const IV: [u64; 8] = [
    0x6a09_e667_f3bc_c908,
    0xbb67_ae85_84ca_a73b,
    0x3c6e_f372_fe94_f82b,
    0xa54f_f53a_5f1d_36f1,
    0x510e_527f_ade6_82d1,
    0x9b05_688c_2b3e_6c1f,
    0x1f83_d9ab_fb41_bd6b,
    0x5be0_cd19_137e_2179,
];

const SIGMA: [[u8; 16]; 10] = [
    [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15],
    [14, 10, 4, 8, 9, 15, 13, 6, 1, 12, 0, 2, 11, 7, 5, 3],
    [11, 8, 12, 0, 5, 2, 15, 13, 10, 14, 3, 6, 7, 1, 9, 4],
    [7, 9, 3, 1, 13, 12, 11, 14, 2, 6, 5, 10, 4, 0, 15, 8],
    [9, 0, 5, 7, 2, 4, 10, 15, 14, 1, 11, 12, 6, 8, 3, 13],
    [2, 12, 6, 10, 0, 11, 8, 3, 4, 13, 7, 5, 15, 14, 1, 9],
    [12, 5, 1, 15, 14, 13, 4, 10, 0, 7, 6, 3, 9, 2, 8, 11],
    [13, 11, 7, 14, 12, 1, 3, 9, 5, 0, 15, 4, 8, 6, 2, 10],
    [6, 15, 14, 9, 11, 3, 0, 8, 12, 2, 13, 7, 1, 4, 10, 5],
    [10, 2, 8, 4, 7, 6, 1, 5, 15, 11, 9, 14, 3, 12, 13, 0],
];

const BLOCK: usize = 128;

/// A hash in progress.
#[derive(Clone)]
pub struct Blake2b {
    h: [u64; 8],
    block: [u8; BLOCK],
    filled: usize,
    /// Bytes compressed so far. Two to the 64 is out of reach.
    done: u64,
}

impl Default for Blake2b {
    fn default() -> Blake2b {
        Blake2b::new()
    }
}

impl Blake2b {
    pub const fn new() -> Blake2b {
        let mut h = IV;
        // The parameter block: 64 bytes out, no key, one lane, depth one.
        h[0] ^= 0x0101_0040;
        Blake2b {
            h,
            block: [0; BLOCK],
            filled: 0,
            done: 0,
        }
    }

    pub fn update(&mut self, data: &[u8]) {
        for &byte in data {
            // A full block waits for more data, because the last one is
            // compressed differently.
            if self.filled == BLOCK {
                self.compress(false);
            }
            if let Some(place) = self.block.get_mut(self.filled) {
                *place = byte;
                self.filled += 1;
            }
        }
    }

    pub fn finish(mut self) -> [u8; 64] {
        for place in self.block.iter_mut().skip(self.filled) {
            *place = 0;
        }
        self.compress(true);
        let mut out = [0; 64];
        for (bytes, word) in out.as_chunks_mut::<8>().0.iter_mut().zip(self.h) {
            *bytes = word.to_le_bytes();
        }
        out
    }

    fn compress(&mut self, last: bool) {
        self.done = self.done.wrapping_add(self.filled as u64);
        self.filled = 0;
        let mut m = [0u64; 16];
        for (word, bytes) in m.iter_mut().zip(self.block.as_chunks::<8>().0) {
            *word = u64::from_le_bytes(*bytes);
        }
        let [h0, h1, h2, h3, h4, h5, h6, h7] = self.h;
        let [i0, i1, i2, i3, i4, i5, i6, i7] = IV;
        let mut v = [
            [h0, h1, h2, h3],
            [h4, h5, h6, h7],
            [i0, i1, i2, i3],
            [i4 ^ self.done, i5, if last { !i6 } else { i6 }, i7],
        ];
        for round in SIGMA.iter().chain(SIGMA.iter().take(2)) {
            let s = round.map(|i| m.get(usize::from(i)).copied().unwrap_or(0));
            mix(&mut v, [s[0], s[2], s[4], s[6]], [s[1], s[3], s[5], s[7]]);
            v[1].rotate_left(1);
            v[2].rotate_left(2);
            v[3].rotate_left(3);
            mix(
                &mut v,
                [s[8], s[10], s[12], s[14]],
                [s[9], s[11], s[13], s[15]],
            );
            v[1].rotate_right(1);
            v[2].rotate_right(2);
            v[3].rotate_right(3);
        }
        let [a, b, c, d] = v;
        let low = a.into_iter().chain(b);
        let high = c.into_iter().chain(d);
        for ((h, low), high) in self.h.iter_mut().zip(low).zip(high) {
            *h ^= low ^ high;
        }
    }
}

/// The mixing function G on the four columns.
fn mix(v: &mut [[u64; 4]; 4], x: [u64; 4], y: [u64; 4]) {
    let [a, b, c, d] = v;
    let rows = a.iter_mut().zip(b).zip(c).zip(d);
    for ((((a, b), c), d), (x, y)) in rows.zip(x.into_iter().zip(y)) {
        *a = a.wrapping_add(*b).wrapping_add(x);
        *d = (*d ^ *a).rotate_right(32);
        *c = c.wrapping_add(*d);
        *b = (*b ^ *c).rotate_right(24);
        *a = a.wrapping_add(*b).wrapping_add(y);
        *d = (*d ^ *a).rotate_right(16);
        *c = c.wrapping_add(*d);
        *b = (*b ^ *c).rotate_right(63);
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::fmt::Write;
    use std::string::String;
    use std::vec::Vec;

    fn hex(data: &[u8]) -> String {
        let mut h = Blake2b::new();
        h.update(data);
        h.finish().iter().fold(String::new(), |mut s, b| {
            write!(s, "{b:02x}").unwrap();
            s
        })
    }

    /// RFC 7693, appendix A.
    #[test]
    fn the_rfcs_example() {
        assert_eq!(
            hex(b"abc"),
            "ba80a53f981c4d0d6a2797b69f12f6e94c212f14685ac4b74b12bb6fdbffa2d1\
             7d87c5392aab792dc252d5de4533cc9518d38aa8dbf1925ab92386edd4009923"
        );
    }

    /// Every length around the block size, against `hashlib.blake2b`: the
    /// hash of the hashes of 0, 1, ... 300 bytes, where byte i is i mod 251.
    #[test]
    fn every_length_to_300() {
        let data: Vec<u8> = (0..300u32).map(|i| (i % 251) as u8).collect();
        let mut all = Blake2b::new();
        for n in 0..=300 {
            let mut h = Blake2b::new();
            h.update(&data[..n]);
            all.update(&h.finish());
        }
        let got = all.finish().iter().fold(String::new(), |mut s, b| {
            write!(s, "{b:02x}").unwrap();
            s
        });
        assert_eq!(got, include_str!("../tests/blake2b-lengths.txt").trim());
    }
}
