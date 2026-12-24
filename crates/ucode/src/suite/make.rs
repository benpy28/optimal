//! Builds updates and containers byte by byte, for the tests.

use std::vec::Vec;

pub fn put(b: &mut [u8], at: usize, v: u32) {
    b[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

fn total(b: &[u8]) -> u32 {
    b.chunks(4)
        .map(|c| u32::from_le_bytes(c.try_into().unwrap()))
        .fold(0, u32::wrapping_add)
}

/// Make the dwords of b[from..to] sum to 0 by setting the one at `at`.
pub fn fix(b: &mut [u8], from: usize, to: usize, at: usize) {
    put(b, at, 0);
    let s = total(&b[from..to]);
    put(b, at, 0u32.wrapping_sub(s));
}

/// An Intel update with `data` bytes of data and these extended entries.
pub fn intel(rev: u32, sig: u32, flags: u32, data: usize, ext: &[(u32, u32)]) -> Vec<u8> {
    let table = if ext.is_empty() {
        0
    } else {
        20 + 12 * ext.len()
    };
    let used = 48 + data + table;
    assert_eq!(used % 1024, 0, "pick a data size that fills whole KiB");
    let mut b = Vec::from_iter((0..used).map(|i| (i * 7) as u8));
    for (at, v) in [
        (0, 1),
        (4, rev),
        (8, 0x1224_2026),
        (12, sig),
        (20, 1),
        (24, flags),
        (28, data as u32),
        (32, used as u32),
        (36, 0),
        (40, 0),
        (44, 0),
    ] {
        put(&mut b, at, v);
    }
    let t = 48 + data;
    if table > 0 {
        b[t..].fill(0);
        put(&mut b, t, ext.len() as u32);
    }
    // The header and data sum to 0, then each entry's checksum, then the
    // table's, so that the whole sums to 0 too.
    fix(&mut b, 0, t, 16);
    let ck = u32::from_le_bytes(b[16..20].try_into().unwrap());
    for (i, &(s, f)) in ext.iter().enumerate() {
        let e = t + 20 + 12 * i;
        put(&mut b, e, s);
        put(&mut b, e + 4, f);
        put(
            &mut b,
            e + 8,
            sig.wrapping_add(flags)
                .wrapping_add(ck)
                .wrapping_sub(s)
                .wrapping_sub(f),
        );
    }
    if table > 0 {
        fix(&mut b, t, used, t + 4);
    }
    b
}

/// An AMD container's magic and table, with its all-zero end entry.
pub fn table(pairs: &[(u32, u16)]) -> Vec<u8> {
    let mut b = std::vec![0; 12 + 16 * (pairs.len() + 1)];
    put(&mut b, 0, 0x0041_4D44);
    put(&mut b, 8, 16 * (pairs.len() as u32 + 1));
    for (i, &(sig, id)) in pairs.iter().enumerate() {
        put(&mut b, 12 + 16 * i, sig);
        put(&mut b, 12 + 16 * i + 12, u32::from(id));
    }
    b
}

/// An AMD patch section. `word12` is the checksum or the base level.
pub fn patch(level: u32, id: u16, word12: u32, body: usize) -> Vec<u8> {
    let mut b = std::vec![0; 8 + 64];
    b.extend((0..body).map(|i| (i * 5) as u8));
    put(&mut b, 0, 1);
    put(&mut b, 4, 64 + body as u32);
    put(&mut b, 8, 0x1224_2026);
    put(&mut b, 12, level);
    put(&mut b, 16, 0x8004);
    put(&mut b, 20, word12);
    put(&mut b, 32, u32::from(id));
    b
}
