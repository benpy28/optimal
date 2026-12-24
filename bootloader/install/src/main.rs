//! optimal-boot-install: puts Optimal Boot's BIOS stage on a disk.
//!
//!   optimal-boot-install bios --image <optimal-boot-bios ELF> --disk <file or device>
//!                             --partition <N> [--sector-size 512|4096]
//!
//! The sector size of a block device comes from the kernel; for an image
//! file it is 512 unless --sector-size says otherwise.
//!
//!   optimal-boot-install cd-image --image <optimal-boot-bios ELF> --out <file>
//!
//! `cd-image` writes the El Torito boot image for a CD; the ISO tool places
//! it (`-b <file> -no-emul-boot -boot-load-size 4 -boot-info-table`), next
//! to the UEFI boot image, which holds the config and kernel for both.
//!
//! For `bios`, partition N (1-based) is the boot volume: the FAT file system holding
//! /boot/optimal-boot.conf. Stage 2 goes into the BIOS boot partition on a
//! GPT disk (type 21686148-6449-6E6F-744E-656564454649), or into the gap
//! between the MBR and the first partition on an MBR disk. Stage 1 goes
//! into the first 440 bytes of sector 0; the disk signature and the
//! partition table after them are never written.
//!
//! Everything is checked before anything is written, and the writes are
//! read back and compared.

use std::fs::OpenOptions;
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::process::ExitCode;

mod plan;

fn usage() -> ExitCode {
    eprintln!(
        "usage: optimal-boot-install bios --image <optimal-boot-bios ELF> --disk <path> --partition <N> [--sector-size 512|4096]\n       optimal-boot-install cd-image --image <optimal-boot-bios ELF> --out <file>"
    );
    ExitCode::from(2)
}

/// A disk image or device opened read-write.
struct FileDisk {
    f: std::fs::File,
    len: u64,
}

impl plan::Disk for FileDisk {
    fn len(&self) -> u64 {
        self.len
    }
    fn read_at(&mut self, off: u64, buf: &mut [u8]) -> Result<(), String> {
        self.f
            .seek(SeekFrom::Start(off))
            .map_err(|e| e.to_string())?;
        self.f
            .read_exact(buf)
            .map_err(|e| format!("read at {off}: {e}"))
    }
}

/// A block device's logical sector size; None for an ordinary file.
fn device_sector_size(f: &std::fs::File) -> Result<Option<usize>, String> {
    let m = f.metadata().map_err(|e| e.to_string())?;
    if !m.file_type().is_block_device() {
        return Ok(None);
    }
    // Linux's dev_t: 12 + 20 bits of major, 8 + 24 bits of minor.
    let r = m.rdev();
    let major = (r >> 8) & 0xfff | (r >> 32) & !0xfff;
    let minor = r & 0xff | (r >> 12) & !0xff & 0xffff_ffff;
    let p = format!("/sys/dev/block/{major}:{minor}/queue/logical_block_size");
    std::fs::read_to_string(&p)
        .map_err(|e| e.to_string())
        .and_then(|s| s.trim().parse().map_err(|_| "not a number".to_string()))
        .map(Some)
        .map_err(|e| format!("cannot read its sector size from {p}: {e} (is it a whole disk?)"))
}

fn read_stages(image: &str) -> Result<plan::Stages, ExitCode> {
    std::fs::read(image)
        .map_err(|e| e.to_string())
        .and_then(|elf| plan::stages_from_elf(&elf))
        .map_err(|e| {
            eprintln!("{image}: {e}");
            ExitCode::FAILURE
        })
}

fn cd_image(args: &[String]) -> ExitCode {
    let (mut image, mut out) = (None, None);
    for a in args.chunks(2) {
        match a {
            [k, v] if k == "--image" => image = Some(v),
            [k, v] if k == "--out" => out = Some(v),
            _ => return usage(),
        }
    }
    let (Some(image), Some(out)) = (image, out) else {
        return usage();
    };
    let stages = match read_stages(image) {
        Ok(s) => s,
        Err(code) => return code,
    };
    let bytes = plan::cd_image(&stages);
    if let Err(e) = std::fs::write(out, &bytes) {
        eprintln!("{out}: {e}");
        return ExitCode::FAILURE;
    }
    println!("Wrote {out}: CD boot image, {} bytes", bytes.len());
    ExitCode::SUCCESS
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("cd-image") {
        return cd_image(&args[1..]);
    }
    if args.first().map(String::as_str) != Some("bios") {
        return usage();
    }
    let mut image = None;
    let mut disk = None;
    let mut partition = None;
    let mut asked = None;
    let mut i = 1;
    while i < args.len() {
        let v = args.get(i + 1).cloned();
        match (args[i].as_str(), v) {
            ("--image", Some(v)) => image = Some(v),
            ("--disk", Some(v)) => disk = Some(v),
            ("--partition", Some(v)) => partition = v.parse::<u32>().ok(),
            ("--sector-size", Some(v)) => match v.parse() {
                Ok(n @ (512 | 4096)) => asked = Some(n),
                _ => return usage(),
            },
            _ => return usage(),
        }
        i += 2;
    }
    let (Some(image), Some(disk_path), Some(partition)) = (image, disk, partition) else {
        return usage();
    };
    let stages = match read_stages(&image) {
        Ok(s) => s,
        Err(code) => return code,
    };
    let f = match OpenOptions::new().read(true).write(true).open(&disk_path) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("{disk_path}: {e}");
            return ExitCode::FAILURE;
        }
    };
    let len = match (&f).seek(SeekFrom::End(0)) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("{disk_path}: {e}");
            return ExitCode::FAILURE;
        }
    };
    let ss = match device_sector_size(&f).and_then(|dev| plan::sector_size(asked, dev)) {
        Ok(ss) => ss,
        Err(e) => {
            eprintln!("{disk_path}: {e}");
            return ExitCode::FAILURE;
        }
    };
    let mut d = FileDisk { f, len };
    let p = match plan::plan(&mut d, &stages, partition, ss) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{disk_path}: {e}");
            return ExitCode::FAILURE;
        }
    };
    for w in &p.writes {
        let r =
            d.f.seek(SeekFrom::Start(w.offset))
                .and_then(|_| d.f.write_all(&w.bytes));
        if let Err(e) = r {
            eprintln!("{disk_path}: write at {}: {e}", w.offset);
            return ExitCode::FAILURE;
        }
    }
    if let Err(e) = d.f.sync_all() {
        eprintln!("{disk_path}: {e}");
        return ExitCode::FAILURE;
    }
    for w in &p.writes {
        let mut back = vec![0u8; w.bytes.len()];
        if plan::Disk::read_at(&mut d, w.offset, &mut back).is_err() || back != w.bytes {
            eprintln!(
                "{disk_path}: read-back at {} does not match what was written",
                w.offset
            );
            return ExitCode::FAILURE;
        }
    }
    println!("{}", p.summary);
    ExitCode::SUCCESS
}
