//! Finding the boot volume on a CD ("El Torito" Bootable CD-ROM Format
//! Specification 1.0, and UEFI 2.10, 13.3.2.1).
//!
//! The disc carries one FAT image, which UEFI firmware boots from: the boot
//! catalog's entry for platform 0xEF. The BIOS stage reads the same image,
//! so both kinds of firmware load the same signed config and kernel, and no
//! ISO 9660 reader is needed.
//!
//! The entry's sector count is not used: it is a 16-bit count of 512-byte
//! sectors, too small for an image of 32 MiB or more, and for those UEFI
//! defines 0 and 1 to mean "to the end of the disc". The FAT's own size
//! bounds every read, inside a window that ends with the disc.

use crate::disk::BlockDevice;

/// A CD's sector size, which every LBA here counts in.
pub const CD_SECTOR: usize = 2048;
/// The boot record volume descriptor's fixed place.
const BOOT_RECORD_LBA: u64 = 17;
const PLATFORM_EFI: u8 = 0xef;
const RECORD: usize = 32;
/// Catalog sectors read at most (256 records; real ones have about five).
const MAX_CATALOG_SECTORS: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CdError {
    ReadFailed,
    /// Not 2048-byte sectors, or no El Torito boot record at sector 17.
    NoBootRecord,
    /// The catalog's checksum, key or record order is wrong.
    BadCatalog,
    /// A good catalog with no bootable UEFI image in it.
    NoEfiImage,
}

impl CdError {
    pub fn describe(&self) -> &'static str {
        match self {
            CdError::ReadFailed => "cannot read the disc",
            CdError::NoBootRecord => "the disc has no El Torito boot record",
            CdError::BadCatalog => "the disc's boot catalog is damaged",
            CdError::NoEfiImage => "the disc's boot catalog has no UEFI image (the boot volume)",
        }
    }
}

fn u16_at(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}
fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}

/// The sum of a validation entry's 16-bit words: zero when it is intact.
fn word_sum(b: &[u8; RECORD]) -> u16 {
    let (words, _) = b.as_chunks::<2>();
    words
        .iter()
        .fold(0, |s, w| s.wrapping_add(u16::from_le_bytes(*w)))
}

/// Reads the catalog record by record, a sector at a time.
struct Catalog<'a, D: BlockDevice> {
    dev: &'a mut D,
    lba: u64,
    next: usize,
    sector: [u8; CD_SECTOR],
}

impl<D: BlockDevice> Catalog<'_, D> {
    fn next(&mut self) -> Result<[u8; RECORD], CdError> {
        let at = self.next * RECORD;
        if at >= MAX_CATALOG_SECTORS * CD_SECTOR {
            return Err(CdError::BadCatalog);
        }
        if at.is_multiple_of(CD_SECTOR) {
            let lba = self.lba + (at / CD_SECTOR) as u64;
            if !self.dev.read(lba, &mut self.sector) {
                return Err(CdError::ReadFailed);
            }
        }
        self.next += 1;
        let o = at % CD_SECTOR;
        Ok(self.sector[o..o + RECORD].try_into().unwrap())
    }
}

/// The LBA of a bootable, no-emulation entry's image.
fn bootable(e: &[u8; RECORD]) -> Option<u64> {
    let lba = u32_at(e, 8) as u64;
    (e[0] == 0x88 && e[1] & 0xf == 0 && lba > BOOT_RECORD_LBA).then_some(lba)
}

/// The first LBA of the disc's UEFI boot image: the first bootable
/// no-emulation entry for platform 0xEF.
pub fn find_efi_image<D: BlockDevice>(dev: &mut D) -> Result<u64, CdError> {
    if dev.sector_size() != CD_SECTOR {
        return Err(CdError::NoBootRecord);
    }
    let total = dev.sectors();
    let mut sector = [0u8; CD_SECTOR];
    if !dev.read(BOOT_RECORD_LBA, &mut sector) {
        return Err(CdError::ReadFailed);
    }
    // Type 0 (boot record), "CD001", version 1, and the system id.
    const ID: &[u8; 30] = b"\0CD001\x01EL TORITO SPECIFICATION";
    if sector[..30] != ID[..] || sector[30..39].iter().any(|&b| b != 0) {
        return Err(CdError::NoBootRecord);
    }
    let mut cat = Catalog {
        lba: u32_at(&sector, 0x47) as u64,
        next: 0,
        sector: [0; CD_SECTOR],
        dev,
    };
    let inside = |lba: u64| total.is_none_or(|n| lba < n);
    if cat.lba <= BOOT_RECORD_LBA || !inside(cat.lba) {
        return Err(CdError::BadCatalog);
    }

    // The validation entry: its 16-bit words add up to zero.
    let v = cat.next()?;
    if v[0] != 1 || v[30] != 0x55 || v[31] != 0xaa || word_sum(&v) != 0 {
        return Err(CdError::BadCatalog);
    }
    let found = |lba: u64| {
        if inside(lba) {
            Ok(lba)
        } else {
            Err(CdError::BadCatalog)
        }
    };
    // The initial entry belongs to the validation entry's platform.
    let initial = cat.next()?;
    if v[1] == PLATFORM_EFI
        && let Some(lba) = bootable(&initial)
    {
        return found(lba);
    }
    // Then sections: a header (0x91 for the last one) and its entries, each
    // with extension records (0x44) while bit 5 of the second byte is set.
    loop {
        let h = cat.next()?;
        let last = match h[0] {
            0x90 => false,
            0x91 => true,
            0 => return Err(CdError::NoEfiImage), // no (more) sections
            _ => return Err(CdError::BadCatalog),
        };
        for _ in 0..u16_at(&h, 2) {
            let e = cat.next()?;
            let mut more = e[1] & 0x20 != 0;
            while more {
                let x = cat.next()?;
                if x[0] != 0x44 {
                    return Err(CdError::BadCatalog);
                }
                more = x[1] & 0x20 != 0;
            }
            if h[1] == PLATFORM_EFI
                && let Some(lba) = bootable(&e)
            {
                return found(lba);
            }
        }
        if last {
            return Err(CdError::NoEfiImage);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::disk::sim::Sparse;
    extern crate std;
    use std::vec;
    use std::vec::Vec;

    const CATALOG: u64 = 33;
    const EFI: u64 = 0xb5;

    fn entry(indicator: u8, media: u8, lba: u32) -> [u8; 32] {
        let mut e = [0u8; 32];
        e[0] = indicator;
        e[1] = media;
        e[6] = 4;
        e[8..12].copy_from_slice(&lba.to_le_bytes());
        e
    }

    fn header(id: u8, platform: u8, n: u16) -> [u8; 32] {
        let mut h = [0u8; 32];
        h[0] = id;
        h[1] = platform;
        h[2..4].copy_from_slice(&n.to_le_bytes());
        h
    }

    /// Worked by hand: 0x0001 (or 0xEF01) + checksum + 0xAA55 = 0 mod 2^16,
    /// so the checksum is 0x55AA for x86 and 0x66AA for UEFI.
    fn validation(platform: u8) -> [u8; 32] {
        let mut v = [0u8; 32];
        v[0] = 1;
        v[1] = platform;
        let sum: u16 = if platform == 0xef { 0x66aa } else { 0x55aa };
        v[28..30].copy_from_slice(&sum.to_le_bytes());
        v[30] = 0x55;
        v[31] = 0xaa;
        v
    }

    fn disc(records: &[[u8; 32]]) -> Sparse {
        let mut d = Sparse::new(2048, 20_000);
        let mut b = vec![0u8; 0x47];
        b[..30].copy_from_slice(b"\0CD001\x01EL TORITO SPECIFICATION");
        b.extend_from_slice(&(CATALOG as u32).to_le_bytes());
        d.write(17 * 2048, &b);
        d.write(CATALOG * 2048, &records.concat());
        d
    }

    /// What xorriso writes for a BIOS and a UEFI image.
    fn usual() -> Vec<[u8; 32]> {
        vec![
            validation(0),
            entry(0x88, 0, 34),
            header(0x91, 0xef, 1),
            entry(0x88, 0, EFI as u32),
        ]
    }

    #[test]
    fn finds_the_efi_image() {
        assert_eq!(find_efi_image(&mut disc(&usual())), Ok(EFI));
        // A UEFI-only disc: the initial entry itself.
        let r = [validation(0xef), entry(0x88, 0, 70)];
        assert_eq!(find_efi_image(&mut disc(&r)), Ok(70));
        // After another section, an entry with two extension records, one
        // marked not bootable, and one with floppy emulation.
        let r = [
            validation(0),
            entry(0x88, 0, 34),
            header(0x90, 0, 1),
            entry(0x88, 0x20, 40),
            entry(0x44, 0x20, 41),
            entry(0x44, 0, 42),
            header(0x91, 0xef, 3),
            entry(0x00, 0, 50),
            entry(0x88, 2, 51),
            entry(0x88, 0, 52),
        ];
        assert_eq!(find_efi_image(&mut disc(&r)), Ok(52));
        // In the catalog's second sector (record 64 on).
        let mut r = vec![validation(0), entry(0x88, 0, 34), header(0x90, 0, 70)];
        r.extend((0..70).map(|i| entry(0x88, 0, 100 + i)));
        r.push(header(0x91, 0xef, 1));
        r.push(entry(0x88, 0, 60));
        assert_eq!(find_efi_image(&mut disc(&r)), Ok(60));
    }

    #[test]
    fn refusals_are_named() {
        let e = |d: &mut Sparse| find_efi_image(d).unwrap_err();
        // BIOS only, with and without an empty section list.
        assert_eq!(e(&mut disc(&usual()[..2])), CdError::NoEfiImage);
        let r = [validation(0), entry(0x88, 0, 34), header(0x91, 0, 0)];
        assert_eq!(e(&mut disc(&r)), CdError::NoEfiImage);
        // Checksum, key, header id, section id, extension id.
        for (record, byte) in [(0, 5), (0, 30), (0, 0), (2, 0)] {
            let mut r = usual();
            r[record][byte] ^= 2;
            assert_eq!(e(&mut disc(&r)), CdError::BadCatalog, "{record} {byte}");
        }
        let mut r = usual();
        r[3][1] = 0x20;
        assert_eq!(e(&mut disc(&r)), CdError::BadCatalog);
        // More entries than the catalog may hold.
        let mut r = usual();
        r[2] = header(0x91, 0, u16::MAX);
        assert_eq!(e(&mut disc(&r)), CdError::BadCatalog);
        // Images past the end of the disc or over the descriptors.
        let mut r = usual();
        r[3] = entry(0x88, 0, 20_000);
        assert_eq!(e(&mut disc(&r)), CdError::BadCatalog);
        r[3] = entry(0x88, 0, 17);
        assert_eq!(e(&mut disc(&r)), CdError::NoEfiImage);
        // The boot record: wrong id, catalog out of range, unreadable.
        let mut d = disc(&usual());
        d.write(17 * 2048 + 8, b"X");
        assert_eq!(e(&mut d), CdError::NoBootRecord);
        for lba in [0u32, 17, 20_000, u32::MAX] {
            let mut d = disc(&usual());
            d.write(17 * 2048 + 0x47, &lba.to_le_bytes());
            assert_eq!(e(&mut d), CdError::BadCatalog, "{lba}");
        }
        for bad in [17, CATALOG] {
            let mut d = disc(&usual());
            d.bad.push(bad);
            assert_eq!(e(&mut d), CdError::ReadFailed);
        }
        assert_eq!(e(&mut Sparse::new(512, 100)), CdError::NoBootRecord);
    }

    #[test]
    fn fuzz_eltorito() {
        // Mutated descriptors and catalogs: never a panic, few reads, and a
        // found image is always on the disc, past the descriptors.
        crate::fuzzkit::run("eltorito", 0xe170, |rng| {
            let mut d = disc(&usual());
            let (at, len) = if rng.below(4) == 0 {
                (17 * 2048, 0x4b)
            } else {
                (CATALOG * 2048, 160)
            };
            let mut b = d.read_bytes(at, len);
            crate::fuzzkit::mutate(rng, &mut b);
            b.truncate(2048);
            if at != 17 * 2048 && b.len() >= 32 && rng.below(2) == 0 {
                // Re-seal the checksum so the section walk is reached too.
                b[28..30].fill(0);
                let sum = word_sum(b[..32].try_into().unwrap());
                b[28..30].copy_from_slice(&sum.wrapping_neg().to_le_bytes());
            }
            d.write(at, &b);
            if let Ok(lba) = find_efi_image(&mut d) {
                assert!(lba > 17 && lba < d.total);
            }
            assert!(d.reads <= 1 + MAX_CATALOG_SECTORS as u64);
        });
    }
}
