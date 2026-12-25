//! CPU microcode, on the boot CPU first and on every other as it starts.
//!
//! Mitigations depend on the microcode revision, so this runs before
//! anything is chosen from it (design/boot.md, "Microcode"). The loader
//! passes the vendors' files as one module; optimal_ucode picks the update
//! for this CPU and checks that it took, and this file supplies the CPU.
//!
//! Under a hypervisor nothing is loaded and no revision is read: the
//! microcode is the host's, and the revision a guest sees is whatever the
//! hypervisor chose to show.
//!
//! The other CPUs get theirs as they start ([`load_here`]), from the same
//! module, which stays in memory: every CPU needs it again after sleep. The
//! threads of a core share one microcode, which the first of them loads; for
//! the next it is then current.

#![allow(
    clippy::expect_used,
    reason = "older than the rule: each is a check that stops the kernel"
)]

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use optimal_mm::PAGE_SIZE;
use optimal_ucode::cpu::{self as model, Cpu, Vendor};
use optimal_ucode::load::{self, Action, LoadError, Processor};

use crate::arch::cpu;
use crate::bootinfo::{BootInfo, Microcode};
use crate::mm::frames;

#[cfg(feature = "ktest")]
mod tests;

const IA32_PLATFORM_ID: u32 = 0x17;
/// Intel: write the address of the update data here to load it.
const IA32_BIOS_UPDT_TRIG: u32 = 0x79;
/// The running revision: Intel's in the high half (after a write of 0 and
/// a CPUID leaf 01h), AMD's patch level in the low half.
const BIOS_SIGN_ID: u32 = 0x8B;
/// AMD: write the address of the patch here to load it.
const AMD_PATCH_LOADER: u32 = 0xC001_0020;

pub struct State {
    /// The part of the boot log line after "microcode: ".
    pub summary: String,
    pub warnings: Vec<String>,
}

/// What this CPU is, as far as microcode goes.
enum Identity {
    Known(Cpu),
    /// Under a hypervisor.
    Guest,
    /// No update format known for it.
    Other,
}

fn identify() -> Identity {
    let l0 = cpu::cpuid(0, 0);
    let l1 = cpu::cpuid(1, 0);
    if cpu::hypervisor() {
        return Identity::Guest;
    }
    let signature = l1.eax;
    let family = model::family(signature);
    match model::vendor(l0.ebx, l0.ecx, l0.edx) {
        Some(Vendor::Intel) if family >= 6 => {
            // Every 64-bit Intel CPU has it; if one faults, no platform bit
            // is known, so nothing can match.
            let Some(id) = cpu::try_read_msr(IA32_PLATFORM_ID) else {
                return Identity::Other;
            };
            Identity::Known(Cpu::Intel {
                signature,
                platform: model::platform_bit(id),
            })
        }
        Some(Vendor::Amd) if family >= 0x10 => Identity::Known(Cpu::Amd { signature }),
        _ => Identity::Other,
    }
}

/// The CPU this runs on.
struct ThisCpu(Cpu);

impl Processor for ThisCpu {
    fn revision(&mut self) -> Option<u32> {
        match self.0 {
            Cpu::Intel { .. } => {
                // SAFETY: writing 0 and running CPUID leaf 01h makes the MSR
                // report the loaded revision (SDM Vol. 3A, "Determining the
                // Signature"); the write changes nothing else.
                if !unsafe { cpu::try_write_msr(BIOS_SIGN_ID, 0) } {
                    return None;
                }
                let _ = cpu::cpuid(1, 0);
                cpu::try_read_msr(BIOS_SIGN_ID).map(|v| (v >> 32) as u32)
            }
            Cpu::Amd { .. } => cpu::try_read_msr(BIOS_SIGN_ID).map(|v| v as u32),
        }
    }

    fn load(&mut self, data: &[u8]) -> Result<(), LoadError> {
        let msr = match self.0 {
            Cpu::Intel { .. } => IA32_BIOS_UPDT_TRIG,
            Cpu::Amd { .. } => AMD_PATCH_LOADER,
        };
        with_aligned(data, self.0.alignment(), |address| {
            // SAFETY: `address` is the linear address of update data for
            // exactly this CPU (optimal_ucode::select), mapped, aligned and
            // checked. The CPU verifies the vendor's signature and otherwise
            // leaves its microcode as it was; a fault is recovered from.
            if unsafe { cpu::try_write_msr(msr, address) } {
                Ok(())
            } else {
                Err(LoadError::Fault)
            }
        })
    }
}

/// Call `f` with the address of `data`, copied first if it isn't aligned to
/// `align` (at most a page).
fn with_aligned(
    data: &[u8],
    align: usize,
    f: impl FnOnce(u64) -> Result<(), LoadError>,
) -> Result<(), LoadError> {
    let at = data.as_ptr() as u64;
    if at.is_multiple_of(align as u64) {
        return f(at);
    }
    let pages = (data.len() as u64).div_ceil(PAGE_SIZE).max(1);
    let order = pages.next_power_of_two().trailing_zeros() as usize;
    let phys = frames::alloc(order).ok_or(LoadError::NoMemory)?;
    let copy = frames::phys_to_virt(phys);
    // SAFETY: the 2^order frames just allocated are ours alone, mapped in the
    // direct map, and hold at least data.len() bytes.
    unsafe { core::ptr::copy_nonoverlapping(data.as_ptr(), copy as *mut u8, data.len()) };
    let r = f(copy);
    frames::free(phys, order).expect("freeing the microcode copy");
    r
}

/// A CPU model and the microcode revision it runs.
pub type Running = (u32, u32);

/// This CPU's, if the kernel manages its microcode.
pub fn running() -> Option<Running> {
    let Identity::Known(cpu) = identify() else {
        return None;
    };
    let (Cpu::Intel { signature, .. } | Cpu::Amd { signature }) = cpu;
    Some((signature, ThisCpu(cpu).revision()?))
}

/// Load the microcode of the CPU this runs on, not the boot CPU. Returns a
/// warning if it is of the boot CPU's model and ends up with another revision:
/// anything else that is wrong the boot CPU has said.
pub fn load_here(info: &BootInfo, boot: Option<Running>) -> Option<String> {
    let state = init(info);
    let (own, boot) = (running()?, boot?);
    (own.0 == boot.0 && own.1 != boot.1).then(|| {
        format!(
            "it runs microcode {:#x} and the boot CPU {:#x} ({})",
            own.1, boot.1, state.summary
        )
    })
}

/// Load the microcode of the CPU this runs on, on the kernel's own page
/// tables, while no other thread of its core runs anything.
pub fn init(info: &BootInfo) -> State {
    let mut warnings = Vec::new();
    let blob: Option<&[u8]> = match info.microcode {
        Microcode::None => None,
        // SAFETY: the range is inside a KernelAndModules entry of the memory
        // map (bootinfo::find_microcode), which the direct map covers and the
        // frame allocator never hands out, so nothing writes to it.
        Microcode::At { phys, len } => Some(unsafe {
            core::slice::from_raw_parts(frames::phys_to_virt(phys) as *const u8, len as usize)
        }),
        Microcode::Unusable(why) => {
            warnings.push(format!("{why}; no microcode loaded"));
            None
        }
    };
    let summary = match identify() {
        Identity::Guest => String::from("the host's (running under a hypervisor)"),
        Identity::Other => String::from("not managed on this CPU"),
        Identity::Known(cpu) => run(cpu, blob, &mut ThisCpu(cpu), &mut warnings),
    };
    State { summary, warnings }
}

/// Update `p`, a `cpu`, from the blob. Returns the summary.
fn run(
    cpu: Cpu,
    blob: Option<&[u8]>,
    p: &mut impl Processor,
    warnings: &mut Vec<String>,
) -> String {
    let who = match cpu {
        Cpu::Intel {
            signature,
            platform,
        } => format!("Intel {signature:08x} platform {platform:#04x}"),
        Cpu::Amd { signature } => format!("AMD {signature:08x}"),
    };
    let Some(r) = load::update(cpu, blob.unwrap_or(&[]), p) else {
        warnings.push(String::from(
            "the CPU does not report its microcode revision; nothing loaded",
        ));
        return format!("{who}, revision unknown");
    };
    let s = &r.selection;
    if let Some(u) = s.unreadable {
        warnings.push(format!(
            "the module makes no sense from offset {:#x} on; only the {} updates before it are used",
            u.offset, s.updates
        ));
    }
    if s.damaged != 0 {
        warnings.push(format!(
            "{} updates for this CPU are damaged or in an unknown form; not used",
            s.damaged
        ));
    }
    if let Some(b) = s.blocked {
        warnings.push(format!(
            "update {:#x} needs microcode {:#x} or later from the firmware first; \
             a firmware update from the PC's maker fixes this",
            b.revision, b.base
        ));
    }
    let wanted = s.best.map_or(0, |b| b.revision);
    let failed = match r.action {
        Action::Nothing | Action::Updated => None,
        Action::NotTaken => Some("the CPU did not take it"),
        Action::Failed(LoadError::Fault) => Some("the CPU faulted on it"),
        Action::Failed(LoadError::NoMemory) => Some("no memory for an aligned copy"),
    };
    if let Some(why) = failed {
        warnings.push(format!("update {wanted:#x} was not loaded: {why}"));
    }
    let before = r.before;
    match (r.action, r.after) {
        (Action::Updated, _) => format!("{who}, revision {before:#x} updated to {wanted:#x}"),
        (_, Some(now)) => {
            let why = match blob {
                None => "no module",
                Some(_) if failed.is_some() => "update failed",
                Some(_) if s.matching == 0 => "no update for this CPU",
                Some(_) if s.blocked.is_some() => "newer update held back",
                Some(_) => "nothing newer",
            };
            format!("{who}, revision {now:#x} ({why})")
        }
        (_, None) => format!("{who}, revision unknown after a failed update"),
    }
}

pub fn report(s: &State) {
    crate::println!("microcode: {}; {} warnings", s.summary, s.warnings.len());
    for w in &s.warnings {
        crate::println!("microcode: warning: {w}");
    }
}
