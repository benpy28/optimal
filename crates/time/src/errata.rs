//! Processors whose TSC-deadline mode cannot be trusted.
//!
//! On several Intel families a write to IA32_TSC_ADJUST (by firmware, or
//! by a kernel correcting it) can leave an armed IA32_TSC_DEADLINE without
//! its interrupt: the timer never fires. Intel fixed it in microcode, and
//! in silicon from Skylake-SP stepping 5. Intel confirmed the divergence
//! from the SDM on LKML (Kevin Stanton, 26 Jan 2017) and gave the fixed
//! microcode revisions per signature that year; the table below lists
//! those facts (model, stepping, first good revision). The code is this
//! crate's own.
//!
//! Policy: when a CPU is affected and its microcode is older than the fix,
//! or the stepping has no known fix, the kernel does not use TSC-deadline
//! mode and programs the LAPIC timer in one-shot mode instead. That costs
//! one division per arming, never a lost timer.
//!
//! Under a hypervisor the LAPIC timer is the hypervisor's emulation, not
//! the silicon's, and the microcode revision the guest reads is whatever
//! the hypervisor chose to report, so no verdict is drawn from it.

/// Family, model and stepping from CPUID leaf 01h EAX, in the "display"
/// form the SDM uses (Vol. 2A, CPUID, figure 3-6).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Signature {
    /// Base family, plus the extended family when the base is 0Fh.
    pub family: u16,
    /// Base model, with the extended model as bits 7:4 when the base
    /// family is 06h or 0Fh.
    pub model: u8,
    pub stepping: u8,
}

impl Signature {
    pub const fn decode(eax: u32) -> Signature {
        let stepping = (eax & 0xF) as u8;
        let base_model = ((eax >> 4) & 0xF) as u8;
        let base_family = ((eax >> 8) & 0xF) as u16;
        let ext_model = ((eax >> 16) & 0xF) as u8;
        let ext_family = ((eax >> 20) & 0xFF) as u16;
        let family = if base_family == 0xF {
            base_family + ext_family
        } else {
            base_family
        };
        let model = if base_family == 0x6 || base_family == 0xF {
            (ext_model << 4) | base_model
        } else {
            base_model
        };
        Signature {
            family,
            model,
            stepping,
        }
    }
}

/// CPUID leaf 00h EBX, EDX, ECX spell "GenuineIntel".
pub const fn intel(ebx: u32, ecx: u32, edx: u32) -> bool {
    // "Genu", "ineI", "ntel" as little-endian words.
    ebx == 0x756E_6547 && edx == 0x4965_6E69 && ecx == 0x6C65_746E
}

/// The microcode revision from IA32_BIOS_SIGN_ID (8Bh) as read after
/// writing 0 to it and running CPUID leaf 01h (SDM Vol. 3A, "Determining
/// the signature"): the high 32 bits.
pub const fn microcode_revision(msr_8b: u64) -> u32 {
    (msr_8b >> 32) as u32
}

/// One row: family 06h `model`, steppings `lo..=hi`, fixed from microcode
/// revision `rev` (0: fixed in silicon).
struct Row {
    model: u8,
    lo: u8,
    hi: u8,
    rev: u32,
}

const fn all(model: u8, rev: u32) -> Row {
    Row {
        model,
        lo: 0,
        hi: 0xF,
        rev,
    }
}

const fn one(model: u8, stepping: u8, rev: u32) -> Row {
    Row {
        model,
        lo: stepping,
        hi: stepping,
        rev,
    }
}

/// Family 06h. A model that has per-stepping rows and a stepping none of
/// them covers has no known fix.
const TABLE: &[Row] = &[
    all(0x3C, 0x22),           // Haswell (client)
    all(0x45, 0x20),           // Haswell ULT
    all(0x46, 0x17),           // Haswell with GT3e
    one(0x3F, 2, 0x3A),        // Haswell-EP
    one(0x3F, 4, 0x0F),        // Haswell-EX
    all(0x3D, 0x25),           // Broadwell (client)
    all(0x47, 0x17),           // Broadwell with GT3e
    all(0x4F, 0x0B00_0020),    // Broadwell-EP/EX
    one(0x56, 2, 0x0000_0011), // Broadwell-DE
    one(0x56, 3, 0x0700_000E),
    one(0x56, 4, 0x0F00_000C),
    one(0x56, 5, 0x0E00_0003),
    one(0x55, 3, 0x0100_0136), // Skylake-SP
    one(0x55, 4, 0x0200_0014),
    Row {
        model: 0x55,
        lo: 5,
        hi: 0xF,
        rev: 0,
    }, // Skylake-SP stepping 5 on (Cascade Lake, Cooper Lake): silicon
    all(0x4E, 0xB2), // Skylake (mobile)
    all(0x5E, 0xB2), // Skylake (desktop)
    all(0x8E, 0x52), // Kaby Lake (mobile)
    all(0x9E, 0x52), // Kaby Lake (desktop)
];

/// What it takes for TSC-deadline mode to be trustworthy on a processor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fix {
    /// Not affected, or fixed in silicon.
    NotNeeded,
    /// Microcode at this revision or later.
    Microcode(u32),
    /// An affected model whose stepping has no known fixed revision.
    Unknown,
}

/// The fix an Intel processor with this signature needs.
pub fn fix(sig: Signature) -> Fix {
    if sig.family != 6 {
        return Fix::NotNeeded;
    }
    let mut model_listed = false;
    for r in TABLE {
        if r.model != sig.model {
            continue;
        }
        model_listed = true;
        if (r.lo..=r.hi).contains(&sig.stepping) {
            return match r.rev {
                0 => Fix::NotNeeded,
                rev => Fix::Microcode(rev),
            };
        }
    }
    if model_listed {
        Fix::Unknown
    } else {
        Fix::NotNeeded
    }
}

/// Whether TSC-deadline mode may be used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Deadline {
    /// Yes: not an affected processor, or its microcode has the fix.
    Usable,
    /// Yes: the timer is a hypervisor's emulation (see the module notes).
    Emulated,
    /// No: an affected processor without the fix. `running` is its
    /// microcode revision.
    Erratum {
        sig: Signature,
        fix: Fix,
        running: u32,
    },
}

/// The verdict. `microcode` is called only for an affected Intel processor
/// outside a hypervisor, so other processors never have MSR 8Bh touched.
pub fn deadline(
    is_intel: bool,
    hypervisor: bool,
    sig: Signature,
    microcode: impl FnOnce() -> u32,
) -> Deadline {
    if !is_intel {
        return Deadline::Usable;
    }
    if hypervisor {
        return Deadline::Emulated;
    }
    let f = fix(sig);
    if f == Fix::NotNeeded {
        return Deadline::Usable;
    }
    let running = microcode();
    match f {
        Fix::Microcode(rev) if running >= rev => Deadline::Usable,
        _ => Deadline::Erratum {
            sig,
            fix: f,
            running,
        },
    }
}
