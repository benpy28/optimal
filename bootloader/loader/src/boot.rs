//! The boot sequence, from the verified config to the jump into the kernel.

use crate::console::{self, Hex, boot_services, runtime_services, system_table};
use crate::efi::{self, ucs2};
use crate::fs::Volume;
use crate::memory::{self, PAGE, Pages};
use crate::slots::{self, Chosen, Place};
use crate::tpm::{self, Tpm};
use crate::{
    LOADER_SVN, MIN_CONFIG_SVN, NAME, TRUSTED_KEYS, VERSION, fatal, gop, hw, menu, println,
};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::convert::Infallible;
use core::ptr;
use optimal_boot_core::acpi::PhysRead;
use optimal_boot_core::memmap::{self, EfiRegion, Override};
use optimal_boot_core::protocol as lp;
use optimal_boot_core::rng::Drbg;
use optimal_boot_core::{config, floorvar, sig, svn, tpmnv};
use optimal_boot_handoff::display::Display;
use optimal_boot_handoff::finish::{
    File, Firmware, Input, MapBounds, Media, Module, Tables, finish,
};
use optimal_boot_handoff::platform::Identity;
use optimal_boot_handoff::sys::{self, Use};

const MAX_KERNEL: u64 = 512 << 20;
const MAX_MODULE: u64 = 1 << 30;

macro_rules! fail {
    ($($arg:tt)*) => { return Err(fatal(format_args!($($arg)*))) };
}

struct Loaded {
    path: String,
    string: String,
    pages: Pages,
    size: u64,
}

/// Reads `<dir>/optimal-boot.conf` and its `.sig` and checks the signature
/// against the built-in keys. The config's pages stay allocated for the
/// whole boot. Returns the bytes and the index of the key that signed them,
/// or the message to fail with.
fn read_signed_config(vol: &Volume, dir: &str) -> Result<(&'static [u8], usize), String> {
    let cfg_path = format!("{dir}/optimal-boot.conf");
    let sig_path = format!("{cfg_path}.sig");
    let (mut cfg_pages, cfg_len) = vol
        .read(&cfg_path, config::MAX_CONFIG_SIZE as u64)
        .map_err(|e| format!("{cfg_path}: {}", e.describe()))?;
    let (mut sig_pages, sig_len) = vol
        .read(&sig_path, 4096)
        .map_err(|e| format!("{sig_path}: {} (the config must be signed)", e.describe()))?;
    let cfg_bytes: &'static [u8] = {
        let b = cfg_pages.bytes();
        // SAFETY: Pages has no Drop: the allocation lives until the kernel
        // runs; nothing frees it.
        unsafe { core::slice::from_raw_parts(b.as_ptr(), cfg_len as usize) }
    };
    let key = sig::verify(
        cfg_bytes,
        &sig_pages.bytes()[..sig_len as usize],
        &TRUSTED_KEYS,
    )
    .map_err(|e| format!("{cfg_path}: {}", e.describe()))?;
    Ok((cfg_bytes, key))
}

/// A config with a valid signature that parses.
struct Picked {
    dir: &'static str,
    /// Its index in `Chosen::dirs`.
    dir_index: usize,
    bytes: &'static [u8],
    key: usize,
    cfg: config::Config<'static>,
}

impl Picked {
    fn read(vol: &Volume, dir: &'static str, dir_index: usize) -> Result<Picked, String> {
        let (bytes, key) = read_signed_config(vol, dir)?;
        let cfg = config::parse(bytes).map_err(|e| {
            format!(
                "{dir}/optimal-boot.conf line {}: {}",
                e.line,
                e.kind.describe()
            )
        })?;
        Ok(Picked {
            dir,
            dir_index,
            bytes,
            key,
            cfg,
        })
    }

    /// Whether the default entry's kernel and modules are all present and
    /// match the config's hashes.
    fn files_match(&self, vol: &Volume) -> bool {
        let e = self.cfg.entry(self.cfg.default);
        let ok = |path: &str, want: &[u8; 64], max: u64| {
            let Ok((mut pages, size)) = vol.read(path, max) else {
                return false;
            };
            let ok = sig::ct_eq(&sig::sha512(&pages.bytes()[..size as usize]), want);
            pages.free();
            ok
        };
        let k = e.kernel();
        ok(k.path, &k.sha512, MAX_KERNEL)
            && e.modules()
                .all(|m| ok(m.file.path, &m.file.sha512, MAX_MODULE))
    }
}

/// The newest config outside this boot's choice that is newer than `svn`
/// and can boot, with the choice changed to it. A config only counts if its
/// files match its hashes and its slot can boot now, so the floor is never
/// above what can boot. Only newer configs have their files read: the
/// others cannot raise the floor.
fn newer_elsewhere(vol: &Volume, chosen: &Chosen, svn: u64) -> Option<(Chosen, Picked)> {
    let mut newer: Vec<(Place, Picked)> = chosen
        .elsewhere()
        .into_iter()
        .filter_map(|place| {
            let p = Picked::read(vol, place.dir(), place.dir_index()).ok()?;
            (p.cfg.svn > svn).then_some((place, p))
        })
        .collect();
    // Stable, so a slot comes before a recovery copy of the same SVN.
    newer.sort_by_key(|(_, p)| core::cmp::Reverse(p.cfg.svn));
    newer
        .into_iter()
        .filter(|(_, p)| p.files_match(vol))
        .find_map(|(place, p)| Some((chosen.redirect(place)?, p)))
}

fn read_var_u8(name: &[u16]) -> Option<u8> {
    let mut data = [0u8; 1];
    let mut size = 1usize;
    let mut attrs = 0u32;
    let s = (runtime_services().get_variable)(
        name.as_ptr(),
        &efi::GLOBAL_VARIABLE_GUID,
        &mut attrs,
        &mut size,
        data.as_mut_ptr() as *mut _,
    );
    (s == efi::SUCCESS && size == 1).then_some(data[0])
}

fn gather_entropy(feat: &hw::Features) -> Drbg {
    let mut d = Drbg::new();
    let mut p: *mut core::ffi::c_void = ptr::null_mut();
    if (boot_services().locate_protocol)(&efi::RNG_GUID, ptr::null(), &mut p) == efi::SUCCESS
        && !p.is_null()
    {
        let rng = p as *mut efi::RngProtocol;
        let mut buf = [0u8; 64];
        // SAFETY: firmware RNG protocol; buf is writable for 64 bytes.
        if unsafe { ((*rng).get_rng)(rng, ptr::null(), buf.len(), buf.as_mut_ptr()) }
            == efi::SUCCESS
        {
            d.mix(b"efi-rng", &buf, 256);
        }
    }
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
    // Timing jitter: never credited, but mixed in.
    for _ in 0..64 {
        let t = hw::rdtsc();
        (boot_services().stall)(1);
        d.mix(b"jitter", &(hw::rdtsc() - t).to_le_bytes(), 0);
    }
    d
}

fn config_table(guid: &efi::Guid) -> Option<u64> {
    let st = system_table();
    // SAFETY: the configuration table array has number_of_table_entries items.
    let tables =
        unsafe { core::slice::from_raw_parts(st.configuration_table, st.number_of_table_entries) };
    tables
        .iter()
        .find(|t| t.guid == *guid)
        .map(|t| t.table as u64)
}

/// Gets the current memory map into `buf`. Returns (size, key, desc_size, desc_version).
fn memory_map(buf: &mut Pages) -> Result<(usize, usize, usize, u32), efi::Status> {
    let mut size = buf.len();
    let mut key = 0usize;
    let mut dsize = 0usize;
    let mut dver = 0u32;
    let s = (boot_services().get_memory_map)(
        &mut size,
        buf.phys as *mut efi::MemoryDescriptor,
        &mut key,
        &mut dsize,
        &mut dver,
    );
    if s != efi::SUCCESS || dsize < core::mem::size_of::<efi::MemoryDescriptor>() {
        return Err(s);
    }
    Ok((size, key, dsize, dver))
}

fn regions(buf: &Pages, size: usize, dsize: usize) -> impl Iterator<Item = EfiRegion> + '_ {
    (0..size / dsize).map(move |i| {
        // SAFETY: the firmware wrote `size` bytes of descriptors, `dsize` apart.
        let d = unsafe {
            ptr::read_unaligned((buf.phys as usize + i * dsize) as *const efi::MemoryDescriptor)
        };
        EfiRegion {
            typ: d.typ,
            start: d.physical_start,
            pages: d.number_of_pages,
        }
    })
}

/// The services the shared handoff code uses at any time.
pub static SERVICES: sys::Services = sys::Services {
    print: console::print,
    alloc: |pages, max, what| {
        let typ = match what {
            Use::Code => efi::LOADER_CODE,
            Use::Data => efi::LOADER_DATA,
        };
        memory::alloc_pages(pages, typ, max)
    },
    alloc_at: |addr, pages| memory::alloc_pages_at(addr, pages, efi::LOADER_DATA),
    alloc_aligned,
    free: memory::free_pages,
    stall_us: |us| {
        if !console::boot_services_active() {
            return false;
        }
        (boot_services().stall)(us as usize);
        true
    },
};

fn alloc_aligned(pages: u64, align: u64) -> Option<u64> {
    if align <= PAGE {
        return memory::alloc_pages(pages, efi::LOADER_DATA, None);
    }
    let extra = align / PAGE - 1;
    let raw = memory::alloc_pages(pages + extra, efi::LOADER_DATA, None)?;
    let aligned = (raw + align - 1) & !(align - 1);
    let head = (aligned - raw) / PAGE;
    if head > 0 {
        memory::free_pages(raw, head);
    }
    let tail = extra - head;
    if tail > 0 {
        memory::free_pages(aligned + pages * PAGE, tail);
    }
    Some(aligned)
}

/// What the shared handoff needs from UEFI.
struct Uefi {
    image: efi::Handle,
    tpm: Option<Tpm>,
    report_pcrs: bool,
    dsize: usize,
    mapbuf: Option<Pages>,
    /// After ExitBootServices: (size, descriptor size, descriptor version).
    final_map: Option<(usize, usize, u32)>,
}

impl Firmware for Uefi {
    const FIRMWARE_TYPE: u64 = lp::FIRMWARE_TYPE_EFI64;

    fn free_ranges(&mut self) -> Vec<(u64, u64)> {
        let Some(probe) = Pages::new(64 * 1024, efi::LOADER_DATA, None) else {
            return Vec::new();
        };
        let mut sz = probe.len();
        let mut key = 0;
        let mut dsize = 0;
        let mut dver = 0;
        let s = (boot_services().get_memory_map)(
            &mut sz,
            probe.phys as *mut _,
            &mut key,
            &mut dsize,
            &mut dver,
        );
        let free = if s == efi::SUCCESS && dsize >= 40 {
            regions(&probe, sz, dsize)
                .filter(|r| r.typ == memmap::EFI_CONVENTIONAL)
                .map(|r| (r.start, r.start + r.pages * PAGE))
                .collect()
        } else {
            Vec::new()
        };
        probe.free();
        free
    }

    fn display(&mut self, want: Option<(u32, u32)>) -> Option<Display> {
        gop::setup(want)
    }

    fn tables(&mut self) -> Tables {
        Tables {
            rsdp: config_table(&efi::ACPI_20_TABLE_GUID)
                .or_else(|| config_table(&efi::ACPI_10_TABLE_GUID)),
            smbios32: config_table(&efi::SMBIOS_TABLE_GUID),
            smbios64: config_table(&efi::SMBIOS3_TABLE_GUID),
        }
    }

    fn date(&mut self) -> Option<i64> {
        // SAFETY: efi::Time is plain data.
        let mut t: efi::Time = unsafe { core::mem::zeroed() };
        if (runtime_services().get_time)(&mut t, ptr::null_mut()) != efi::SUCCESS {
            return None;
        }
        optimal_boot_core::time::unix_time(
            t.year,
            t.month,
            t.day,
            t.hour,
            t.minute,
            t.second,
            t.time_zone,
        )
    }

    fn event_log(&mut self, wanted: bool) -> Option<Vec<u8>> {
        let log = match (&self.tpm, wanted) {
            (Some(t), true) => t.event_log(),
            _ => None,
        };
        if self.report_pcrs
            && let Some(pcrs) = self.tpm.as_ref().and_then(|t| t.read_pcrs(&[8, 9]))
        {
            println!("OPTIMAL-BOOT: PCR8 sha256 {}", Hex(&pcrs[0]));
            println!("OPTIMAL-BOOT: PCR9 sha256 {}", Hex(&pcrs[1]));
        }
        log
    }

    fn mapped_ranges(&mut self, overrides: &mut Vec<Override>) {
        let mapped = lp::MEMMAP_RESERVED_MAPPED;
        let mem = Identity;
        let st = system_table() as *const _ as u64;
        let sys = system_table();
        overrides.push(Override {
            start: st,
            end: st + sys.hdr.header_size as u64,
            typ: mapped,
        });
        let rt = sys.runtime_services as u64;
        overrides.push(Override {
            start: rt,
            end: rt + runtime_services().hdr.header_size as u64,
            typ: mapped,
        });
        let ct = sys.configuration_table as u64;
        overrides.push(Override {
            start: ct,
            end: ct + (sys.number_of_table_entries * 24) as u64,
            typ: mapped,
        });
        let fv = sys.firmware_vendor as u64;
        if fv != 0 {
            let mut n = 0u64;
            while n < 512 && mem.u16(fv + 2 * n).is_some_and(|c| c != 0) {
                n += 1;
            }
            overrides.push(Override {
                start: fv,
                end: fv + 2 * (n + 1),
                typ: mapped,
            });
        }
    }

    fn efi_system_table(&self) -> Option<u64> {
        Some(system_table() as *const _ as u64)
    }

    fn map_bounds(&mut self, revision: u64) -> Result<MapBounds, String> {
        let mut map_size = 0usize;
        let mut key = 0usize;
        let mut dsize = 0usize;
        let mut dver = 0u32;
        (boot_services().get_memory_map)(
            &mut map_size,
            ptr::null_mut(),
            &mut key,
            &mut dsize,
            &mut dver,
        );
        if dsize < 40 {
            dsize = 48;
        }
        self.dsize = dsize;
        let desc_cap = map_size / dsize + 256;
        let mut end = 0;
        let Some(mut tmp) = Pages::new((desc_cap * dsize) as u64, efi::LOADER_DATA, None) else {
            return Err("out of memory".into());
        };
        if let Ok((sz, _, ds, _)) = memory_map(&mut tmp) {
            for r in regions(&tmp, sz, ds) {
                if lp::MEMMAP_RESERVED != memmap::efi_to_limine(r.typ, revision)
                    || r.typ == memmap::EFI_RUNTIME_SERVICES_CODE
                {
                    end = end.max(r.start.saturating_add(r.pages * PAGE));
                }
            }
        }
        tmp.free();
        Ok(MapBounds {
            regions: desc_cap,
            overrides: 0,
            phys_end: end,
        })
    }

    fn map_buffers(&mut self, bounds: &MapBounds) -> Result<(), String> {
        let bytes = (bounds.regions * self.dsize) as u64;
        self.mapbuf = Some(Pages::new(bytes, efi::LOADER_DATA, None).ok_or("out of memory")?);
        Ok(())
    }

    fn with_map<R>(
        &mut self,
        f: impl FnOnce(&mut dyn Iterator<Item = EfiRegion>, &[Override]) -> R,
    ) -> Result<R, String> {
        let buf = self.mapbuf.as_mut().ok_or("no memory map buffer")?;
        let (size, ds) = match self.final_map {
            Some((size, ds, _)) => (size, ds),
            None => match memory_map(buf) {
                Ok((size, _, ds, _)) => (size, ds),
                Err(s) => return Err(format!("cannot read the memory map (status {s:#x})")),
            },
        };
        Ok(f(&mut regions(buf, size, ds), &[]))
    }

    fn exit(&mut self) -> Result<(), String> {
        let buf = self.mapbuf.as_mut().ok_or("no memory map buffer")?;
        for _ in 0..16 {
            let Ok((size, key, ds, dv)) = memory_map(buf) else {
                continue;
            };
            if (boot_services().exit_boot_services)(self.image, key) == efi::SUCCESS {
                self.final_map = Some((size, ds, dv));
                console::boot_services_exited();
                return Ok(());
            }
        }
        Err("the firmware refused ExitBootServices".into())
    }

    fn die(&self, msg: core::fmt::Arguments) -> ! {
        println!("OPTIMAL-BOOT: FATAL: {msg}");
        (runtime_services().reset_system)(efi::RESET_COLD, efi::LOAD_ERROR, 0, ptr::null());
    }

    fn efi_memory_map(&self) -> Option<[u64; 4]> {
        let (size, ds, dv) = self.final_map?;
        Some([
            self.mapbuf.as_ref()?.phys,
            size as u64,
            ds as u64,
            dv as u64,
        ])
    }
}

pub fn run(image: efi::Handle) -> Result<Infallible, efi::Status> {
    let bs = boot_services();
    (bs.set_watchdog_timer)(0, 0, 0, ptr::null());
    let t_init = hw::rdtsc();
    println!("{NAME} {VERSION}");
    let feat = hw::features();
    // The trampoline programs the PAT unconditionally; every x86-64 CPU has
    // one, so a CPU claiming otherwise is refused rather than half-handled.
    if !feat.pat {
        fail!("this CPU reports no PAT, which every x86-64 CPU has");
    }
    let rng = gather_entropy(&feat);

    let secure_boot = read_var_u8(&ucs2::<11>("SecureBoot")) == Some(1);
    let setup_mode = read_var_u8(&ucs2::<10>("SetupMode")) == Some(1);
    println!(
        "Secure Boot: {}",
        if secure_boot {
            "on"
        } else if setup_mode {
            "off (setup mode)"
        } else {
            "off"
        }
    );

    // ---- The signed config ----
    let vol = match Volume::open(image) {
        Ok(v) => v,
        Err(e) => fail!("{}", e.describe()),
    };
    // The slot (and the state write that uses one of its tries) comes
    // before any config is read.
    let mut chosen = slots::choose(&vol);
    // One directory, or the two recovery copies: the newest valid config.
    let mut best: Option<Picked> = None;
    let mut first_err: Option<String> = None;
    for (dir_index, &dir) in chosen.dirs.iter().enumerate() {
        match Picked::read(&vol, dir, dir_index) {
            Ok(p) => {
                if best.as_ref().is_none_or(|b| p.cfg.svn > b.cfg.svn) {
                    best = Some(p);
                }
            }
            Err(m) => {
                first_err.get_or_insert(m);
            }
        }
    }
    let Some(mut picked) = best else {
        fail!("{}", first_err.unwrap_or_default());
    };

    // ---- Anti-rollback, before any file the config names is booted ----
    // The TPM counter and its base, at fixed handles with fixed attribute
    // rules (core/src/tpmnv.rs). Nothing the loader state says can lower
    // the floor: the recorded SRK name only turns "not set up" into
    // "cleared" (the same rule) and adds a warning.
    let tpm = Tpm::find();
    let (srk_rec, srk_len) = slots::recorded_srk_name();
    let srk_rec = &srk_rec[..srk_len];
    let authority = match &tpm {
        Some(t) => {
            let counter = t.nv_index(tpmnv::COUNTER_HANDLE);
            let base = t.nv_index(tpmnv::BASE_HANDLE);
            tpmnv::authority(true, counter, base, !srk_rec.is_empty())
        }
        // No TPM (B2): the floor variable, non-volatile and
        // boot-services-only, so the OS cannot write it.
        None => {
            let mut buf = [0u8; 64];
            let (attrs, s, size) = slots::read_floor_var(&mut buf);
            let read = match s {
                efi::NOT_FOUND => floorvar::Read::Missing,
                efi::SUCCESS if size <= buf.len() => floorvar::Read::Present {
                    attrs,
                    data: &buf[..size],
                },
                _ => floorvar::Read::Failed,
            };
            floorvar::authority(read, !srk_rec.is_empty())
        }
    };
    if authority == svn::Authority::None(svn::NoAuthority::VariableBad) {
        println!(
            "Floor: WARNING: the floor variable OptimalBootFloor is damaged or was not written by Optimal Boot"
        );
    }
    // With neither, the newest config that can boot sets the floor, wherever
    // it is. If that is not this boot's choice, the choice is below the
    // floor and the newest one boots instead.
    if svn::counts_configs(authority)
        && let Some((c, p)) = newer_elsewhere(&vol, &chosen, picked.cfg.svn)
    {
        (chosen, picked) = (c, p);
    }
    let Picked {
        dir: cfg_dir,
        dir_index,
        bytes: cfg_bytes,
        key: key_index,
        cfg,
    } = picked;
    let boot_slot = chosen.booted(dir_index);
    let cfg_path = format!("{cfg_dir}/optimal-boot.conf");
    let key_id = sig::key_id(&TRUSTED_KEYS[key_index]);
    println!(
        "Config: {cfg_path} ({}), signature valid (key {})",
        chosen.label,
        Hex(&key_id[..8])
    );

    // The first PCR 8 event: the loader's SVN and the key that signed the
    // config, so a policy sees both before anything the config says.
    let mut measured_ok = true;
    if let Some(t) = &tpm {
        let mut ev = [0u8; 128];
        let n = svn::event_text(LOADER_SVN, &key_id, &mut ev);
        let text = core::str::from_utf8(&ev[..n]).unwrap_or("");
        measured_ok &= t.measure(tpm::PCR_CONFIG, text.as_bytes(), text);
    }

    let mut srk_read = [0u8; 66];
    let srk_read = tpm
        .as_ref()
        .and_then(|t| t.object_name(tpmnv::SRK_HANDLE, &mut srk_read))
        .map(|n| &srk_read[..n]);
    // A counter below its base cannot happen on an intact TPM, and
    // svn::floor treats it as cleared too.
    let cleared = match authority {
        svn::Authority::None(svn::NoAuthority::TpmCleared) => true,
        svn::Authority::TpmCounter { counter, base } => counter < base,
        _ => false,
    };
    if cleared {
        println!(
            "TPM: WARNING: the anti-rollback counter is missing or not as Optimal defines it: the TPM was cleared or tampered with"
        );
    }
    if authority == svn::Authority::None(svn::NoAuthority::TpmUnreadable) {
        println!("TPM: WARNING: the anti-rollback counter could not be read");
    }
    if tpmnv::srk_check(srk_rec, srk_read) == tpmnv::SrkCheck::Differs {
        println!(
            "TPM: WARNING: the storage root key differs from the one recorded: the TPM was cleared or the record was changed"
        );
    }
    // Without a counter or variable, this is the newest config that can
    // boot (`newer_elsewhere` above).
    let floor = svn::floor(MIN_CONFIG_SVN, authority, Some(cfg.svn));
    if !svn::admits(floor, cfg.svn) {
        fail!(
            "{cfg_path}: config SVN {} is below the floor {} ({}); reinstall from signed media",
            cfg.svn,
            floor.value,
            floor.rule.describe()
        );
    }
    println!(
        "SVN: loader {LOADER_SVN}, config {}, floor {} ({})",
        cfg.svn,
        floor.value,
        floor.rule.describe()
    );

    if let Some(t) = &tpm {
        measured_ok &= t.measure(
            tpm::PCR_CONFIG,
            cfg_bytes,
            &format!("optimal-boot config {cfg_path}"),
        );
    }

    let entry = cfg.entry(menu::choose(&cfg));
    println!("Booting: {}", entry.title);
    if let Some(t) = &tpm {
        let desc = format!("optimal-boot entry {} cmdline {}", entry.id, entry.cmdline);
        measured_ok &= t.measure(tpm::PCR_CONFIG, desc.as_bytes(), &desc);
    }

    // ---- Every file, verified against the config's hashes ----
    let mut load =
        |path: &str, want: &[u8; 64], max: u64, what: &str| -> Result<(Pages, u64), efi::Status> {
            let (mut pages, size) = match vol.read(path, max) {
                Ok(f) => f,
                Err(e) => fail!("{path}: {}", e.describe()),
            };
            let data = &pages.bytes()[..size as usize];
            if !sig::ct_eq(&sig::sha512(data), want) {
                fail!("{path}: SHA-512 does not match the signed config (file changed or damaged)");
            }
            if let Some(t) = &tpm {
                measured_ok &= t.measure(
                    tpm::PCR_IMAGES,
                    data,
                    &format!("optimal-boot {what} {path}"),
                );
            }
            Ok((pages, size))
        };
    let kref = entry.kernel();
    let (kfile, ksize) = load(kref.path, &kref.sha512, MAX_KERNEL, "kernel")?;
    let mut modules: Vec<Loaded> = Vec::new();
    for m in entry.modules() {
        let (pages, size) = load(m.file.path, &m.file.sha512, MAX_MODULE, "module")?;
        modules.push(Loaded {
            path: m.file.path.into(),
            string: m.string.into(),
            pages,
            size,
        });
    }
    drop(load);
    match (&tpm, measured_ok) {
        (Some(t), true) if t.sha256_active => println!("TPM: measured into PCR 8 and 9"),
        (Some(_), true) => {
            println!("TPM: measured into PCR 8 and 9 (WARNING: the SHA-256 bank is not active)")
        }
        (Some(_), false) => {
            println!("TPM: WARNING: a measurement failed; sealed secrets will not unlock")
        }
        (None, _) => println!("TPM: none found, boot is not measured"),
    }

    let input = Input {
        name: NAME,
        version: VERSION,
        feat,
        rng,
        t_init,
        kaslr: cfg.kaslr,
        resolution: cfg.resolution,
        boot_slot,
        cmdline: entry.cmdline,
        kernel_path: kref.path,
        kernel: File {
            phys: kfile.phys,
            len: kfile.len() as u64,
            size: ksize,
        },
        modules: modules
            .into_iter()
            .map(|m| Module {
                file: File {
                    phys: m.pages.phys,
                    len: m.pages.len() as u64,
                    size: m.size,
                },
                path: m.path,
                string: m.string,
            })
            .collect(),
        media: Media {
            optical: vol.info.optical,
            partition_index: vol.info.partition_index,
            mbr_disk_id: vol.info.mbr_disk_id,
            gpt_disk_uuid: vol.info.gpt_disk_uuid,
            gpt_part_uuid: vol.info.gpt_part_uuid,
        },
    };
    let mut uefi = Uefi {
        image,
        tpm,
        report_pcrs: cfg.report_pcrs,
        dsize: 48,
        mapbuf: None,
        final_map: None,
    };
    match finish(&mut uefi, input) {
        Ok(never) => match never {},
        Err(e) => fail!("{e}"),
    }
}
