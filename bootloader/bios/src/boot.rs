//! The BIOS boot sequence, from the boot volume to verified files. It
//! mirrors the UEFI loader's (loader/src/boot.rs) step for step; from the
//! kernel load on, both run the same code (handoff/src/finish.rs).

use crate::console::Hex;
use crate::disk::BiosDisk;
use crate::handoff::Bios;
use crate::mem::{self, Pages};
use crate::{LOADER_SVN, MIN_CONFIG_SVN, NAME, TRUSTED_KEYS, VERSION, fatal, hw, menu, println};
use alloc::vec::Vec;
use optimal_boot_core::crc32::Crc32;
use optimal_boot_core::disk::{BlockDevice, Window};
use optimal_boot_core::eltorito;
use optimal_boot_core::fat::{Fat, FatError, FileRef};
use optimal_boot_core::part::{self, Mbr};
use optimal_boot_core::protocol as lp;
use optimal_boot_core::rng::Drbg;
use optimal_boot_core::{config, sig, svn};
use optimal_boot_handoff::finish::{File, Input, Media, Module, finish};

const CONFIG_PATH: &str = "/boot/optimal-boot.conf";
const SIG_PATH: &str = "/boot/optimal-boot.conf.sig";
const MAX_KERNEL: u64 = 512 << 20;
const MAX_MODULE: u64 = 1 << 30;

/// Installer-written header at the start of stage 2 (stage2.s).
#[repr(C)]
struct Header {
    magic: [u8; 8],
    size: u32,
    crc: u32,
    volume_kind: u8,
    mbr_index: u8,
    _r0: u16,
    sector_size: u32,
    volume_lba: u64,
    gpt_guid: [u8; 16],
    version: u32,
}

const VOLUME_GPT: u8 = 1;
const VOLUME_MBR: u8 = 2;
const VOLUME_CD: u8 = 3;
const HEADER_LEN: usize = 0x40;

unsafe extern "C" {
    static stage2_header: Header;
    static __stage2_file_end: u8;
}

fn header() -> &'static Header {
    // SAFETY: the header is the first thing in stage 2, written by the
    // installer and never changed at run time.
    unsafe { &*core::ptr::addr_of!(stage2_header) }
}

/// Checks stage 2 against the CRC the installer recorded: a damaged or
/// half-written install stops here with a clear message, instead of
/// running whatever the disk returned. (On BIOS nothing verifies stage 2
/// cryptographically; that is what boot tier B4 means.)
pub fn check_self() -> Result<(), &'static str> {
    let h = header();
    let start = h as *const Header as u64;
    let file_end = core::ptr::addr_of!(__stage2_file_end) as u64;
    let len = h.size as u64;
    if &h.magic != b"OBSTAGE2" || h.version != 2 {
        return Err("stage 2 header is not valid (reinstall)");
    }
    if len != file_end - start {
        return Err("stage 2 size in its header is wrong (reinstall)");
    }
    // SAFETY: stage 1 loaded `len` bytes from `start`.
    let body = unsafe {
        core::slice::from_raw_parts(
            (start + HEADER_LEN as u64) as *const u8,
            len as usize - HEADER_LEN,
        )
    };
    let mut c = Crc32::new();
    c.update(body);
    if c.finish() != h.crc {
        return Err("stage 2 is damaged: its CRC does not match (reinstall)");
    }
    Ok(())
}

fn gather_entropy(feat: &hw::Features) -> Drbg {
    let mut d = Drbg::new();
    for (present, label, f) in [
        (
            feat.rdseed,
            &b"rdseed"[..],
            hw::rdseed as fn() -> Option<u64>,
        ),
        (feat.rdrand, b"rdrand", hw::rdrand),
    ] {
        if present {
            for _ in 0..8 {
                if let Some(v) = f() {
                    d.mix(label, &v.to_le_bytes(), 32);
                }
            }
        }
    }
    // Timing jitter around BIOS waits: never credited, but mixed in.
    for _ in 0..64 {
        let t = hw::rdtsc();
        crate::bios::wait_us(1);
        d.mix(b"jitter", &(hw::rdtsc() - t).to_le_bytes(), 0);
    }
    d
}

struct Volume {
    disk: BiosDisk,
    start: u64,
    sectors: u64,
    media: Media,
}

impl Volume {
    fn fat(&mut self) -> Result<Fat<'_, BiosDisk>, FatError> {
        let w = Window::new(&mut self.disk, self.start, self.sectors).ok_or(FatError::BadBpb)?;
        Fat::mount(w)
    }

    /// Reads a whole file of at most `max` bytes into fresh pages.
    fn read(&mut self, path: &str, max: u64) -> Result<(Pages, u64), FatError> {
        let mut fat = self.fat()?;
        let f: FileRef = fat.open(path)?;
        if f.size as u64 > max {
            return Err(FatError::TooLarge);
        }
        let mut pages = Pages::new(f.size as u64).ok_or(FatError::TooLarge)?;
        fat.read(&f, &mut pages.bytes()[..f.size as usize])?;
        Ok((pages, f.size as u64))
    }
}

fn open_volume(drive: u8) -> Volume {
    let h = header();
    let mut disk = match BiosDisk::open(drive, h.sector_size) {
        Ok(d) => d,
        Err(e) => fatal(format_args!("boot disk {drive:#04x}: {e}")),
    };
    let ss = disk.sector_size();
    if h.volume_kind == VOLUME_CD {
        // The FAT image UEFI firmware would boot from. The FAT's own size
        // bounds it, inside what is left of the disc.
        let start = match eltorito::find_efi_image(&mut disk) {
            Ok(lba) => lba,
            Err(e) => fatal(format_args!("boot volume: {}", e.describe())),
        };
        println!("Boot volume: CD, UEFI boot image at LBA {start}");
        return Volume {
            sectors: disk.sectors().unwrap_or(u32::MAX as u64) - start,
            disk,
            start,
            media: Media {
                optical: true,
                ..Media::default()
            },
        };
    }
    let mut s0 = [0u8; 4096];
    if !disk.read(0, &mut s0[..ss]) {
        fatal(format_args!("boot disk {drive:#04x}: cannot read sector 0"));
    }
    let mbr = match Mbr::parse(&s0[..ss.max(512)], disk.sectors()) {
        Ok(m) => m,
        Err(e) => fatal(format_args!("boot disk: {}", e.describe())),
    };
    // The limine_file media fields: like the UEFI loader, a GPT disk
    // reports its GUIDs and an MBR disk its signature (bytes 440-443).
    let mut media = Media::default();
    let (start, sectors, what) = match h.volume_kind {
        VOLUME_GPT => match part::gpt_find(&mut disk, &h.gpt_guid, h.volume_lba) {
            Ok(f) => {
                media.gpt_disk_uuid = f.disk_guid;
                media.gpt_part_uuid = f.part.unique_guid;
                if f.used_backup {
                    println!(
                        "WARNING: the primary GPT is damaged; using the backup copy (repair the disk)"
                    );
                }
                (
                    f.part.start_lba,
                    f.part.end_lba - f.part.start_lba + 1,
                    f.part.index,
                )
            }
            Err(e) => fatal(format_args!("boot volume: {}", e.describe())),
        },
        VOLUME_MBR => match mbr.volume(h.mbr_index, h.volume_lba) {
            Ok(e) => {
                media.mbr_disk_id = u32::from_le_bytes(s0[440..444].try_into().unwrap());
                (e.start_lba as u64, e.sectors as u64, h.mbr_index as u32)
            }
            Err(e) => fatal(format_args!("boot volume: {}", e.describe())),
        },
        _ => fatal(format_args!(
            "stage 2 has no boot volume recorded (reinstall)"
        )),
    };
    println!(
        "Boot volume: {} partition {what}, {} sectors of {ss} bytes at LBA {start}",
        if h.volume_kind == VOLUME_GPT {
            "GPT"
        } else {
            "MBR"
        },
        sectors
    );
    media.partition_index = what;
    Volume {
        disk,
        start,
        sectors,
        media,
    }
}

/// `self_check` is check_self()'s result, taken before anything wrote to
/// stage 2's data.
pub fn run(drive: u8, self_check: Result<(), &'static str>, t_init: u64) -> ! {
    println!("{NAME} {VERSION} (BIOS)");
    if let Err(e) = self_check {
        fatal(format_args!("{e}"));
    }
    let feat = hw::features();
    if !feat.pat {
        fatal(format_args!(
            "this CPU reports no PAT, which every x86-64 CPU has"
        ));
    }
    // SAFETY: the BIOS data area word at 0x413 is conventional memory in KiB.
    let conv_kib = unsafe { core::ptr::read_volatile(0x413 as *const u16) } as u64;
    if conv_kib * 1024 < crate::bios::BOUNCE + crate::bios::BOUNCE_LEN as u64 {
        fatal(format_args!(
            "only {conv_kib} KiB of conventional memory: the EBDA overlaps the disk buffer"
        ));
    }
    if let Err(e) = mem::init() {
        fatal(format_args!("{}", e.describe()));
    }
    let rng = gather_entropy(&feat);
    println!("Secure Boot: not available (BIOS); boot tier B4");

    // ---- The signed config ----
    let mut vol = open_volume(drive);
    let (mut cfg_pages, cfg_len) = match vol.read(CONFIG_PATH, config::MAX_CONFIG_SIZE as u64) {
        Ok(f) => f,
        Err(e) => fatal(format_args!("{CONFIG_PATH}: {}", e.describe())),
    };
    let (mut sig_pages, sig_len) = match vol.read(SIG_PATH, 4096) {
        Ok(f) => f,
        Err(e) => fatal(format_args!(
            "{SIG_PATH}: {} (the config must be signed)",
            e.describe()
        )),
    };
    let cfg_bytes: &'static [u8] = {
        let b = cfg_pages.bytes();
        // SAFETY: the pages are never freed before the kernel runs.
        unsafe { core::slice::from_raw_parts(b.as_ptr(), cfg_len as usize) }
    };
    let sig_bytes = &sig_pages.bytes()[..sig_len as usize];
    let key_index = match sig::verify(cfg_bytes, sig_bytes, &TRUSTED_KEYS) {
        Ok(i) => i,
        Err(e) => fatal(format_args!("{CONFIG_PATH}: {}", e.describe())),
    };
    println!(
        "Config: signature valid (key {})",
        Hex(&sig::key_id(&TRUSTED_KEYS[key_index])[..8])
    );
    let cfg = match config::parse(cfg_bytes) {
        Ok(c) => c,
        Err(e) => fatal(format_args!(
            "{CONFIG_PATH} line {}: {}",
            e.line,
            e.kind.describe()
        )),
    };
    // ---- Anti-rollback, before any file the config names is read ----
    // As on UEFI (loader/src/boot.rs): no counter or floor variable is read
    // yet, so the floor is the built-in minimum (or this config, if newer).
    // BIOS has one config directory, so this config is the newest present.
    let floor = svn::floor(
        MIN_CONFIG_SVN,
        svn::Authority::None(svn::NoAuthority::NotSetUp),
        Some(cfg.svn),
    );
    if !svn::admits(floor, cfg.svn) {
        fatal(format_args!(
            "{CONFIG_PATH}: config SVN {} is below the floor {} ({}); reinstall from signed media",
            cfg.svn,
            floor.value,
            floor.rule.describe()
        ));
    }
    println!(
        "SVN: loader {LOADER_SVN}, config {}, floor {} ({})",
        cfg.svn,
        floor.value,
        floor.rule.describe()
    );
    let entry = cfg.entry(menu::choose(&cfg));
    println!("Booting: {}", entry.title);
    println!("TPM: not used by the BIOS stage yet, boot is not measured");

    // ---- Every file, verified against the config's hashes ----
    let mut load = |path: &str, want: &[u8; 64], max: u64| -> (Pages, u64) {
        let (mut pages, size) = match vol.read(path, max) {
            Ok(f) => f,
            Err(e) => fatal(format_args!("{path}: {}", e.describe())),
        };
        if !sig::ct_eq(&sig::sha512(&pages.bytes()[..size as usize]), want) {
            fatal(format_args!(
                "{path}: SHA-512 does not match the signed config (file changed or damaged)"
            ));
        }
        (pages, size)
    };
    let kref = entry.kernel();
    let (kfile, ksize) = load(kref.path, &kref.sha512, MAX_KERNEL);
    let mut modules: Vec<Module> = Vec::new();
    for m in entry.modules() {
        let (pages, size) = load(m.file.path, &m.file.sha512, MAX_MODULE);
        modules.push(Module {
            path: m.file.path.into(),
            string: m.string.into(),
            file: File {
                phys: pages.phys,
                len: pages.len,
                size,
            },
        });
    }
    println!(
        "Files: kernel and {} module(s) match the signed config (kernel file at {:#x})",
        modules.len(),
        kfile.phys
    );

    // ---- The handoff (shared with the UEFI loader) ----
    let tsc = hw::rdtsc() - t_init;
    println!("OPTIMAL-BOOT: BIOS stage: files verified ({tsc} TSC ticks)");
    let input = Input {
        name: NAME,
        version: VERSION,
        feat,
        rng,
        t_init,
        kaslr: cfg.kaslr,
        resolution: cfg.resolution,
        // The BIOS stage has no A/B slots (no variable store to count in).
        boot_slot: lp::BootSlot::NONE,
        cmdline: entry.cmdline,
        kernel_path: kref.path,
        kernel: File {
            phys: kfile.phys,
            len: kfile.len,
            size: ksize,
        },
        modules,
        media: vol.media,
    };
    match finish(&mut Bios::new(), input) {
        Ok(never) => match never {},
        Err(e) => fatal(format_args!("{e}")),
    }
}
