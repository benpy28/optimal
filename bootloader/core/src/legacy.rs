//! What a BIOS boot finds without UEFI's tables: the ACPI RSDP and SMBIOS
//! entry points by scanning low memory, the date from the CMOS clock, and
//! the framebuffer modes VBE offers. Pure logic over a `PhysRead` or raw
//! register and table bytes, so it is tested on the host.

use crate::acpi::{Acpi, PhysRead};

/// Where the RSDP may be on a BIOS system (ACPI 6.5, 5.2.5.1): the first
/// 1 KiB of the EBDA (its segment is the word at 0x40E), then the BIOS
/// area 0xE0000-0xFFFFF, on 16-byte boundaries (a structure may start
/// anywhere in an area). The first one whose checksums hold is the one. An
/// EBDA segment below 0x50 would be the IVT or the BIOS data area: ignored.
pub fn find_rsdp(mem: &impl PhysRead) -> Option<u64> {
    let ebda = mem
        .u16(0x40e)
        .map(|s| (s as u64) << 4)
        .filter(|&e| e >= 0x500);
    let mut areas = [(0u64, 0u64); 2];
    let mut n = 0;
    if let Some(e) = ebda {
        areas[n] = (e, e + 1024);
        n += 1;
    }
    areas[n] = (0xe_0000, 0x10_0000);
    n += 1;
    for &(start, end) in &areas[..n] {
        let mut a = start;
        while a < end {
            let mut sig = [0u8; 8];
            if mem.read(a, &mut sig) && &sig == b"RSD PTR " && Acpi::new(mem, a).is_some() {
                return Some(a);
            }
            a += 16;
        }
    }
    None
}

fn sum_ok(mem: &impl PhysRead, at: u64, len: usize) -> bool {
    let mut b = [0u8; 256];
    let Some(buf) = b.get_mut(..len) else {
        return false;
    };
    mem.read(at, buf) && buf.iter().fold(0u8, |s, &x| s.wrapping_add(x)) == 0
}

/// The SMBIOS 2.1 (32-bit, `_SM_`) and 3.0 (64-bit, `_SM3_`) entry points,
/// found on 16-byte boundaries in 0xF0000-0xFFFFF (SMBIOS 3.7, 5.2.1 and
/// 5.2.2), each only if its checksums hold.
pub fn find_smbios(mem: &impl PhysRead) -> (Option<u64>, Option<u64>) {
    let (mut s32, mut s64) = (None, None);
    let mut a = 0xf_0000u64;
    while a < 0x10_0000 {
        let mut sig = [0u8; 5];
        if mem.read(a, &mut sig) {
            if s64.is_none() && &sig == b"_SM3_" {
                let len = mem.u8(a + 6).unwrap_or(0) as usize;
                if len >= 24 && sum_ok(mem, a, len) {
                    s64 = Some(a);
                }
            } else if s32.is_none() && &sig[..4] == b"_SM_" {
                let len = mem.u8(a + 5).unwrap_or(0) as usize;
                let mut dmi = [0u8; 5];
                if len >= 31
                    && sum_ok(mem, a, len)
                    && mem.read(a + 0x10, &mut dmi)
                    && &dmi == b"_DMI_"
                    && sum_ok(mem, a + 0x10, 15)
                {
                    s32 = Some(a);
                }
            }
        }
        a += 16;
    }
    (s32, s64)
}

/// The CMOS real-time clock's registers, as read (MC146818: seconds 0x00,
/// minutes 0x02, hours 0x04, day 0x07, month 0x08, year 0x09, status B
/// 0x0B), plus the century register the FADT names, if any.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Cmos {
    pub second: u8,
    pub minute: u8,
    pub hour: u8,
    pub day: u8,
    pub month: u8,
    pub year: u8,
    pub century: Option<u8>,
    pub status_b: u8,
}

fn from_bcd(v: u8) -> Option<u8> {
    let (hi, lo) = (v >> 4, v & 0xf);
    (hi <= 9 && lo <= 9).then_some(hi * 10 + lo)
}

/// Seconds since the Unix epoch for a CMOS reading. Status B bit 2 says
/// binary (else BCD) and bit 1 says 24-hour (else 12-hour, with bit 7 of
/// the hour meaning PM). The clock is taken as UTC, as the firmware keeps
/// no time zone; with no century register, the century is 20.
pub fn cmos_unix(c: &Cmos) -> Option<i64> {
    let binary = c.status_b & 4 != 0;
    let h24 = c.status_b & 2 != 0;
    let conv = |v: u8| if binary { Some(v) } else { from_bcd(v) };
    let pm = !h24 && c.hour & 0x80 != 0;
    let mut hour = conv(c.hour & if h24 { 0xff } else { 0x7f })?;
    if !h24 {
        if !(1..=12).contains(&hour) {
            return None;
        }
        hour = hour % 12 + if pm { 12 } else { 0 };
    }
    let century = match c.century {
        Some(v) => conv(v)? as u16,
        None => 20,
    };
    let year = century * 100 + conv(c.year)? as u16;
    crate::time::unix_time(
        year,
        conv(c.month)?,
        conv(c.day)?,
        hour,
        conv(c.minute)?,
        conv(c.second)?,
        2047,
    )
}

/// A VBE mode usable as a linear framebuffer (VBE 3.0, 4F01h ModeInfoBlock).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VbeMode {
    pub number: u16,
    pub width: u16,
    pub height: u16,
    pub pitch: u16,
    pub bpp: u8,
    pub red: (u8, u8),
    pub green: (u8, u8),
    pub blue: (u8, u8),
    pub base: u32,
}

/// Parses a 256-byte ModeInfoBlock. Only direct-colour graphics modes that
/// are supported, have a linear framebuffer, and have 16, 24 or 32 bits per
/// pixel are kept. With VBE 3.0 or later the linear-mode pitch and masks
/// (offsets 0x32 and 0x36) are the ones that apply to the LFB.
pub fn vbe_mode(number: u16, info: &[u8; 256], vbe3: bool) -> Option<VbeMode> {
    let u16_at = |o: usize| u16::from_le_bytes([info[o], info[o + 1]]);
    let attr = u16_at(0);
    // Supported (bit 0), graphics (bit 4), linear framebuffer (bit 7).
    if attr & 0x91 != 0x91 {
        return None;
    }
    let bpp = info[0x19];
    // Memory model 6 = direct colour.
    if info[0x1b] != 6 || !matches!(bpp, 16 | 24 | 32) {
        return None;
    }
    let (pitch, m) = if vbe3 {
        (u16_at(0x32), 0x36)
    } else {
        (u16_at(0x10), 0x1f)
    };
    let mode = VbeMode {
        number,
        width: u16_at(0x12),
        height: u16_at(0x14),
        pitch,
        bpp,
        red: (info[m], info[m + 1]),
        green: (info[m + 2], info[m + 3]),
        blue: (info[m + 4], info[m + 5]),
        base: u32::from_le_bytes([info[0x28], info[0x29], info[0x2a], info[0x2b]]),
    };
    let fits = |(size, shift): (u8, u8)| size > 0 && size as u16 + shift as u16 <= bpp as u16;
    let row = mode.width as u32 * bpp as u32 / 8;
    if mode.width == 0
        || mode.height == 0
        || (pitch as u32) < row
        || mode.base == 0
        || !fits(mode.red)
        || !fits(mode.green)
        || !fits(mode.blue)
    {
        return None;
    }
    Some(mode)
}

/// The preferred resolution in an EDID block: the first detailed timing
/// descriptor (EDID 1.4, 3.10.2), when the base block's checksum holds.
pub fn edid_preferred(edid: &[u8]) -> Option<(u16, u16)> {
    let b = edid.get(..128)?;
    if b[..8] != [0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0]
        || b.iter().fold(0u8, |s, &x| s.wrapping_add(x)) != 0
    {
        return None;
    }
    let d = &b[54..72];
    if d[0] == 0 && d[1] == 0 {
        return None; // a display descriptor, not a timing
    }
    let w = d[2] as u16 | ((d[4] as u16 >> 4) << 8);
    let h = d[5] as u16 | ((d[7] as u16 >> 4) << 8);
    (w > 0 && h > 0).then_some((w, h))
}

/// Which mode to set: the one asked for if offered; else the display's
/// preferred resolution; else 1024x768; else the largest. Among modes of
/// one resolution, the most bits per pixel.
pub fn vbe_choose(
    modes: &[VbeMode],
    want: Option<(u32, u32)>,
    preferred: Option<(u16, u16)>,
) -> Option<usize> {
    let best_at = |w: u32, h: u32| {
        (0..modes.len())
            .filter(|&i| modes[i].width as u32 == w && modes[i].height as u32 == h)
            .max_by_key(|&i| modes[i].bpp)
    };
    if let Some((w, h)) = want
        && let Some(i) = best_at(w, h)
    {
        return Some(i);
    }
    if let Some((w, h)) = preferred
        && let Some(i) = best_at(w as u32, h as u32)
    {
        return Some(i);
    }
    best_at(1024, 768).or_else(|| {
        (0..modes.len())
            .max_by_key(|&i| (modes[i].width as u64 * modes[i].height as u64, modes[i].bpp))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acpi::sim::{Mem, rsdp};
    extern crate std;
    use std::vec;
    use std::vec::Vec;

    fn low(at: u64, bytes: &[u8]) -> Vec<u8> {
        // 0x400..0x100000 as one block, with `bytes` placed at `at`.
        let mut m = vec![0u8; 0x10_0000 - 0x400];
        m[(at - 0x400) as usize..][..bytes.len()].copy_from_slice(bytes);
        m
    }

    #[test]
    fn rsdp_in_bios_area() {
        let r = rsdp(0, 0x1000);
        let mem = Mem(vec![(0x400, low(0xf_5a30, &r))]);
        assert_eq!(find_rsdp(&mem), Some(0xf_5a30));
    }

    #[test]
    fn rsdp_in_ebda_first() {
        let r = rsdp(0, 0x1000);
        let mut m = low(0xe_0010, &r);
        m[(0x9_fc10 - 0x400)..][..r.len()].copy_from_slice(&r);
        m[0x40e - 0x400..][..2].copy_from_slice(&0x9fc0u16.to_le_bytes());
        let mem = Mem(vec![(0x400, m)]);
        assert_eq!(find_rsdp(&mem), Some(0x9_fc10));
    }

    #[test]
    fn rsdp_beyond_first_kib_of_ebda_is_not_searched() {
        let r = rsdp(0, 0x1000);
        let mut m = low(0x9_fc00 + 1024, &r);
        m[0x40e - 0x400..][..2].copy_from_slice(&0x9fc0u16.to_le_bytes());
        assert_eq!(find_rsdp(&Mem(vec![(0x400, m)])), None);
    }

    #[test]
    fn rsdp_starting_in_last_ebda_paragraph_is_found() {
        let r = rsdp(0, 0x1000);
        let mut m = low(0x9_fc00 + 1008, &r);
        m[0x40e - 0x400..][..2].copy_from_slice(&0x9fc0u16.to_le_bytes());
        assert_eq!(find_rsdp(&Mem(vec![(0x400, m)])), Some(0x9_fc00 + 1008));
    }

    #[test]
    fn no_ebda_means_no_ivt_scan() {
        // EBDA word 0: the IVT at 0 is not an EBDA, even if it holds an
        // RSDP-shaped structure.
        let r = rsdp(0, 0x1000);
        let mut m = vec![0u8; 0x10_0000];
        m[0x100..][..r.len()].copy_from_slice(&r);
        assert_eq!(find_rsdp(&Mem(vec![(0, m)])), None);
    }

    #[test]
    fn rsdp_bad_checksum_or_misaligned_skipped() {
        let mut bad = rsdp(0, 0x1000);
        bad[8] ^= 1;
        let good = rsdp(0, 0x2000);
        let mut m = low(0xe_0000, &bad);
        m[0xe_0108 - 0x400..][..good.len()].copy_from_slice(&good); // not 16-aligned
        // Only 16 bytes of it are below 1 MiB, and nothing is above here:
        // the read past the end fails rather than wrapping.
        m[0xf_fff0 - 0x400..][..16].copy_from_slice(&good[..16]);
        assert_eq!(find_rsdp(&Mem(vec![(0x400, m)])), None);
    }

    fn sm2(table: u32, len: u16) -> Vec<u8> {
        let mut e = vec![0u8; 31];
        e[..4].copy_from_slice(b"_SM_");
        e[5] = 31;
        e[6] = 2;
        e[7] = 8;
        e[0x10..0x15].copy_from_slice(b"_DMI_");
        e[0x16..0x18].copy_from_slice(&len.to_le_bytes());
        e[0x18..0x1c].copy_from_slice(&table.to_le_bytes());
        crate::acpi::sim::fix(&mut e[0x10..0x1f], 5);
        crate::acpi::sim::fix(&mut e, 4);
        e
    }

    fn sm3(table: u64) -> Vec<u8> {
        let mut e = vec![0u8; 24];
        e[..5].copy_from_slice(b"_SM3_");
        e[6] = 24;
        e[7] = 3;
        e[0x0c..0x10].copy_from_slice(&0x400u32.to_le_bytes());
        e[0x10..0x18].copy_from_slice(&table.to_le_bytes());
        crate::acpi::sim::fix(&mut e, 5);
        e
    }

    #[test]
    fn smbios_both_entry_points() {
        let mut m = low(0xf_0a00, &sm2(0xe_8000, 0x200));
        let three = sm3(0x7fe0_0000);
        m[0xf_0b10 - 0x400..][..24].copy_from_slice(&three);
        assert_eq!(
            find_smbios(&Mem(vec![(0x400, m)])),
            (Some(0xf_0a00), Some(0xf_0b10))
        );
    }

    #[test]
    fn smbios3_checksum_covers_its_stated_length() {
        // A 32-byte 3.x entry point (longer than today's 24): the checksum
        // is over all 32 bytes, and bytes 24-31 are not zero.
        let mut e = sm3(0x7fe0_0000);
        e.extend_from_slice(&[0x11; 8]);
        e[6] = 32;
        crate::acpi::sim::fix(&mut e, 5);
        let m = low(0xf_0400, &e);
        assert_eq!(find_smbios(&Mem(vec![(0x400, m)])), (None, Some(0xf_0400)));
        // A 2.1 entry point claiming 16 bytes (its checksum fixed over
        // them): shorter than the 31 the format has, so refused.
        let mut e2 = sm2(0xe_8000, 0x200);
        e2[5] = 16;
        crate::acpi::sim::fix(&mut e2[..16], 4);
        let m = low(0xf_0400, &e2);
        assert_eq!(find_smbios(&Mem(vec![(0x400, m)])), (None, None));
        // Shorter than 24 bytes: not a 3.0 entry point.
        let mut short = sm3(0x7fe0_0000);
        short[6] = 20;
        crate::acpi::sim::fix(&mut short[..20], 5);
        let m = low(0xf_0400, &short);
        assert_eq!(find_smbios(&Mem(vec![(0x400, m)])), (None, None));
    }

    #[test]
    fn smbios_checks() {
        // Entry checksum wrong.
        let mut a = sm2(0xe_8000, 0x200);
        a[4] ^= 1;
        // Intermediate checksum wrong (entry checksum fixed up again).
        let mut b = sm2(0xe_8000, 0x200);
        b[0x15] ^= 1;
        crate::acpi::sim::fix(&mut b, 4);
        // No _DMI_ anchor.
        let mut c = sm2(0xe_8000, 0x200);
        c[0x10] = b'X';
        crate::acpi::sim::fix(&mut c[0x10..0x1f], 5);
        crate::acpi::sim::fix(&mut c, 4);
        // 3.0 entry with a bad checksum; one in the E segment (not searched).
        let mut d = sm3(0x1000);
        d[5] ^= 1;
        let mut m = low(0xf_0000, &a);
        m[0xf_0100 - 0x400..][..31].copy_from_slice(&b);
        m[0xf_0200 - 0x400..][..31].copy_from_slice(&c);
        m[0xf_0300 - 0x400..][..24].copy_from_slice(&d);
        m[0xe_0000 - 0x400..][..24].copy_from_slice(&sm3(0x1000));
        assert_eq!(find_smbios(&Mem(vec![(0x400, m)])), (None, None));
    }

    /// [second, minute, hour, day, month, year], century, status B.
    fn cmos([s, mi, h, d, mo, y]: [u8; 6], c: Option<u8>, b: u8) -> Cmos {
        Cmos {
            second: s,
            minute: mi,
            hour: h,
            day: d,
            month: mo,
            year: y,
            century: c,
            status_b: b,
        }
    }

    #[test]
    fn cmos_bcd_24h() {
        // 2026-12-03 01:02:03 UTC = 1796259723 (worked out with timegm).
        let c = cmos([0x03, 0x02, 0x01, 0x03, 0x12, 0x26], Some(0x20), 0x02);
        assert_eq!(cmos_unix(&c), Some(1_796_259_723));
        // Without a century register: 20xx.
        assert_eq!(cmos_unix(&Cmos { century: None, ..c }), Some(1_796_259_723));
    }

    #[test]
    fn cmos_binary_and_12h() {
        // Binary, 24h: 2099-12-31 23:59:59 = 4102444799.
        let c = cmos([59, 59, 23, 31, 12, 99], Some(20), 0x06);
        assert_eq!(cmos_unix(&c), Some(4_102_444_799));
        // BCD 12-hour: 1 PM is 0x81; 2026-12-03 13:00:00 = 1796302800.
        let pm = cmos([0, 0, 0x81, 0x03, 0x12, 0x26], None, 0);
        assert_eq!(cmos_unix(&pm), Some(1_796_302_800));
        // 12:30 AM is 0x12 (hour 0): 2026-12-03 00:30:00 = 1796257800.
        let am = cmos([0, 0x30, 0x12, 0x03, 0x12, 0x26], None, 0);
        assert_eq!(cmos_unix(&am), Some(1_796_257_800));
        // 12 PM (0x92) is noon.
        let noon = cmos([0, 0, 0x92, 0x03, 0x12, 0x26], None, 0);
        assert_eq!(cmos_unix(&noon), Some(1_796_302_800 - 3600));
    }

    #[test]
    fn cmos_garbage_refused() {
        let ok = cmos([0, 0, 0x01, 0x03, 0x12, 0x26], None, 0x02);
        assert!(cmos_unix(&ok).is_some());
        assert_eq!(cmos_unix(&Cmos { minute: 0x5a, ..ok }), None); // not BCD
        // 0xA5 would be year 105 if the tens digit were not checked.
        assert_eq!(cmos_unix(&Cmos { year: 0xa5, ..ok }), None);
        assert_eq!(cmos_unix(&Cmos { month: 0x13, ..ok }), None);
        assert_eq!(cmos_unix(&Cmos { hour: 0x24, ..ok }), None);
        let h12 = Cmos { status_b: 0, ..ok };
        assert_eq!(cmos_unix(&Cmos { hour: 0x00, ..h12 }), None); // no hour 0 in 12h
        assert_eq!(cmos_unix(&Cmos { hour: 0x13, ..h12 }), None);
        assert_eq!(
            cmos_unix(&Cmos {
                century: Some(0xff),
                ..ok
            }),
            None
        );
    }

    fn info(w: u16, h: u16, bpp: u8, pitch: u16, base: u32) -> [u8; 256] {
        let mut b = [0u8; 256];
        b[0..2].copy_from_slice(&0x9bu16.to_le_bytes());
        b[0x10..0x12].copy_from_slice(&(pitch / 2).to_le_bytes()); // banked pitch differs
        b[0x12..0x14].copy_from_slice(&w.to_le_bytes());
        b[0x14..0x16].copy_from_slice(&h.to_le_bytes());
        b[0x19] = bpp;
        b[0x1b] = 6;
        b[0x1f..0x25].copy_from_slice(&[5, 11, 6, 5, 5, 0]); // banked masks (565)
        b[0x28..0x2c].copy_from_slice(&base.to_le_bytes());
        b[0x32..0x34].copy_from_slice(&pitch.to_le_bytes());
        b[0x36..0x3c].copy_from_slice(&[8, 16, 8, 8, 8, 0]);
        b
    }

    #[test]
    fn vbe_linear_fields_on_vbe3() {
        let m = vbe_mode(0x118, &info(1024, 768, 32, 4096, 0xfd00_0000), true).unwrap();
        assert_eq!(
            m,
            VbeMode {
                number: 0x118,
                width: 1024,
                height: 768,
                pitch: 4096,
                bpp: 32,
                red: (8, 16),
                green: (8, 8),
                blue: (8, 0),
                base: 0xfd00_0000,
            }
        );
        // VBE 2: the banked fields.
        let mut b2 = info(1024, 768, 32, 4096, 0xfd00_0000);
        b2[0x10..0x12].copy_from_slice(&4096u16.to_le_bytes());
        let m2 = vbe_mode(0x118, &b2, false).unwrap();
        assert_eq!((m2.pitch, m2.red, m2.blue), (4096, (5, 11), (5, 0)));
        // The banked pitch (half the linear one here) is too short on VBE 2.
        assert_eq!(vbe_mode(0x118, &info(1024, 768, 32, 4096, 1), false), None);
    }

    #[test]
    fn vbe_unusable_modes_dropped() {
        let ok = info(800, 600, 32, 3200, 0xfd00_0000);
        assert!(vbe_mode(1, &ok, true).is_some());
        let mut no_lfb = ok;
        no_lfb[0] &= !0x80;
        let mut text = ok;
        text[0] &= !0x10;
        let mut unsupported = ok;
        unsupported[0] &= !1;
        let mut packed = ok;
        packed[0x1b] = 4;
        let mut bpp8 = ok;
        bpp8[0x19] = 8;
        let short_pitch = info(800, 600, 32, 3196, 0xfd00_0000);
        let no_base = info(800, 600, 32, 3200, 0);
        let mut mask_out = ok;
        mask_out[0x36..0x38].copy_from_slice(&[8, 25]);
        let mut mask_zero = ok;
        mask_zero[0x3a] = 0;
        let zero_w = info(0, 600, 32, 3200, 0xfd00_0000);
        for b in [
            no_lfb,
            text,
            unsupported,
            packed,
            bpp8,
            short_pitch,
            no_base,
            mask_out,
            mask_zero,
            zero_w,
        ] {
            assert_eq!(vbe_mode(1, &b, true), None);
        }
    }

    fn edid(w: u16, h: u16) -> Vec<u8> {
        let mut e = vec![0u8; 128];
        e[..8].copy_from_slice(&[0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0]);
        e[54..56].copy_from_slice(&14850u16.to_le_bytes()); // pixel clock
        e[56] = w as u8;
        e[58] = ((w >> 8) as u8) << 4;
        e[59] = h as u8;
        e[61] = ((h >> 8) as u8) << 4;
        crate::acpi::sim::fix(&mut e, 127);
        e
    }

    #[test]
    fn edid_first_timing() {
        assert_eq!(edid_preferred(&edid(1920, 1080)), Some((1920, 1080)));
        let mut bad = edid(1920, 1080);
        bad[127] ^= 1;
        assert_eq!(edid_preferred(&bad), None);
        let mut hdr = edid(1920, 1080);
        hdr[1] = 0;
        crate::acpi::sim::fix(&mut hdr, 127);
        assert_eq!(edid_preferred(&hdr), None);
        let mut desc = edid(1920, 1080);
        desc[54] = 0;
        desc[55] = 0;
        crate::acpi::sim::fix(&mut desc, 127);
        assert_eq!(edid_preferred(&desc), None);
        assert_eq!(edid_preferred(&edid(1920, 1080)[..127]), None);
    }

    fn m(number: u16, width: u16, height: u16, bpp: u8) -> VbeMode {
        VbeMode {
            number,
            width,
            height,
            pitch: width * 4,
            bpp,
            red: (8, 16),
            green: (8, 8),
            blue: (8, 0),
            base: 1,
        }
    }

    /// Mutated mode blocks, EDIDs and clock readings never panic, and what
    /// is accepted keeps the promised invariants.
    #[test]
    fn fuzz_legacy_parsers() {
        crate::fuzzkit::run("legacy", 0x1e6a, |rng| {
            let mut b = info(800, 600, 32, 3200, 0xfd00_0000).to_vec();
            crate::fuzzkit::mutate(rng, &mut b);
            b.resize(256, 0);
            let block: [u8; 256] = b[..256].try_into().unwrap();
            if let Some(m) = vbe_mode(1, &block, rng.below(2) == 1) {
                assert!(m.width > 0 && m.height > 0 && m.base != 0);
                assert!(m.pitch as u32 >= m.width as u32 * m.bpp as u32 / 8);
                for (size, shift) in [m.red, m.green, m.blue] {
                    assert!(size > 0 && size as u16 + shift as u16 <= m.bpp as u16);
                }
            }
            let mut e = edid(1920, 1080);
            crate::fuzzkit::mutate(rng, &mut e);
            if let Some((w, h)) = edid_preferred(&e) {
                assert!(w > 0 && h > 0 && w < 4096 && h < 4096);
            }
            let c = Cmos {
                second: rng.next() as u8,
                minute: rng.next() as u8,
                hour: rng.next() as u8,
                day: rng.next() as u8,
                month: rng.next() as u8,
                year: rng.next() as u8,
                century: (rng.below(2) == 1).then(|| rng.next() as u8),
                status_b: rng.next() as u8,
            };
            if let Some(t) = cmos_unix(&c) {
                // 1970 to the end of 9999.
                assert!((0..253_402_300_800).contains(&t));
            }
        });
    }

    #[test]
    fn vbe_choice_order() {
        let modes = [
            m(1, 640, 480, 32),
            m(2, 1024, 768, 16),
            m(3, 1024, 768, 32),
            m(4, 1280, 1024, 32),
            m(5, 1920, 1080, 24),
        ];
        assert_eq!(
            vbe_choose(&modes, Some((640, 480)), Some((1920, 1080))),
            Some(0)
        );
        // Asked for one that is not offered: fall through to EDID.
        assert_eq!(
            vbe_choose(&modes, Some((800, 600)), Some((1920, 1080))),
            Some(4)
        );
        assert_eq!(vbe_choose(&modes, None, Some((1280, 1024))), Some(3));
        assert_eq!(vbe_choose(&modes, None, Some((2560, 1440))), Some(2));
        assert_eq!(vbe_choose(&modes, None, None), Some(2));
        let no_xga = [
            m(1, 640, 480, 32),
            m(4, 1280, 1024, 16),
            m(5, 1280, 1024, 32),
        ];
        assert_eq!(vbe_choose(&no_xga, None, None), Some(2));
        assert_eq!(vbe_choose(&[], None, None), None);
    }
}
