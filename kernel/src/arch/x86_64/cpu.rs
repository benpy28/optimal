//! Control registers, CPU feature detection and the security baseline.

use core::arch::x86_64::{__cpuid_count, CpuidResult};
use core::arch::{asm, global_asm};

/// What CPUID says for `leaf` and `sub`-leaf. Leaves past the highest one the
/// CPU has give the highest one's (Intel) or zeros (AMD).
pub fn cpuid(leaf: u32, sub: u32) -> CpuidResult {
    __cpuid_count(leaf, sub)
}

pub fn read_cr0() -> u64 {
    let v;
    // SAFETY: reading CR0 has no side effects at ring 0.
    unsafe { asm!("mov {}, cr0", out(reg) v, options(nomem, nostack, preserves_flags)) };
    v
}

pub fn read_cr2() -> u64 {
    let v;
    // SAFETY: reading CR2 has no side effects at ring 0.
    unsafe { asm!("mov {}, cr2", out(reg) v, options(nomem, nostack, preserves_flags)) };
    v
}

pub fn read_cr3() -> u64 {
    let v;
    // SAFETY: reading CR3 has no side effects at ring 0.
    unsafe { asm!("mov {}, cr3", out(reg) v, options(nomem, nostack, preserves_flags)) };
    v
}

pub fn read_cr4() -> u64 {
    let v;
    // SAFETY: reading CR4 has no side effects at ring 0.
    unsafe { asm!("mov {}, cr4", out(reg) v, options(nomem, nostack, preserves_flags)) };
    v
}

/// # Safety
/// The new CR0 must keep paging and protected mode enabled.
unsafe fn write_cr0(v: u64) {
    // SAFETY: the caller keeps the CPU in a valid mode.
    unsafe { asm!("mov cr0, {}", in(reg) v, options(nostack, preserves_flags)) };
}

/// # Safety
/// The new CR4 must keep PAE/long-mode requirements and only enable features
/// the CPU reports.
pub unsafe fn write_cr4(v: u64) {
    // SAFETY: the caller only sets supported bits.
    unsafe { asm!("mov cr4, {}", in(reg) v, options(nostack, preserves_flags)) };
}

pub fn read_msr(msr: u32) -> u64 {
    let (lo, hi): (u32, u32);
    // SAFETY: only called with architectural MSRs this kernel checked support for.
    unsafe {
        asm!("rdmsr", in("ecx") msr, out("eax") lo, out("edx") hi, options(nomem, nostack, preserves_flags))
    };
    (u64::from(hi) << 32) | u64::from(lo)
}

/// # Safety
/// Writing an MSR changes CPU behaviour; the value must be valid for `msr`.
pub unsafe fn write_msr(msr: u32, value: u64) {
    // SAFETY: the caller guarantees the value is valid for this MSR.
    unsafe {
        asm!("wrmsr", in("ecx") msr, in("eax") value as u32, in("edx") (value >> 32) as u32,
             options(nostack, preserves_flags))
    };
}

// RDMSR and WRMSR that survive a #GP. The faulting instruction is at a
// known address, and the #GP handler (idt::dispatch, through msr_recovery)
// continues at the routine's own failure exit instead of crashing. Both
// use only registers the C calling convention lets a function clobber.
//   try_rdmsr_raw(edi: msr, rsi: *mut u64) -> eax: 1 if read, 0 on a fault
//   try_wrmsr_raw(edi: msr, rsi: value) -> eax: 1 if written, 0 on a fault
global_asm!(
    ".section .text.try_msr, \"ax\"",
    ".global try_rdmsr_raw",
    "try_rdmsr_raw:",
    "    mov ecx, edi",
    ".global try_rdmsr_insn",
    "try_rdmsr_insn:",
    "    rdmsr",
    "    mov [rsi], eax",
    "    mov [rsi + 4], edx",
    "    mov eax, 1",
    "    ret",
    ".global try_wrmsr_raw",
    "try_wrmsr_raw:",
    "    mov ecx, edi",
    "    mov eax, esi",
    "    mov rdx, rsi",
    "    shr rdx, 32",
    ".global try_wrmsr_insn",
    "try_wrmsr_insn:",
    "    wrmsr",
    "    mov eax, 1",
    "    ret",
    ".global try_msr_failed",
    "try_msr_failed:",
    "    xor eax, eax",
    "    ret",
);

unsafe extern "C" {
    fn try_rdmsr_raw(msr: u32, out: *mut u64) -> u32;
    fn try_wrmsr_raw(msr: u32, value: u64) -> u32;
    // Labels inside the routines above: only their addresses are used.
    fn try_rdmsr_insn();
    fn try_wrmsr_insn();
    fn try_msr_failed();
}

/// The RDMSR and the WRMSR above, whose faults are recovered from.
pub fn msr_recovery_points() -> [u64; 2] {
    [
        try_rdmsr_insn as *const () as u64,
        try_wrmsr_insn as *const () as u64,
    ]
}

/// Where to continue after a #GP at `rip`, if it is one of those two.
pub fn msr_recovery(rip: u64) -> Option<u64> {
    msr_recovery_points()
        .contains(&rip)
        .then_some(try_msr_failed as *const () as u64)
}

/// Read an MSR this CPU may not have: None if it faults.
pub fn try_read_msr(msr: u32) -> Option<u64> {
    let mut v = 0;
    // SAFETY: a fault on the RDMSR comes back as 0 (msr_recovery), and
    // `v` is a valid place for the 8 bytes.
    (unsafe { try_rdmsr_raw(msr, &raw mut v) } != 0).then_some(v)
}

/// Write an MSR, returning false if the CPU faults on it.
///
/// # Safety
/// As for `write_msr`, except that the CPU may refuse the value.
pub unsafe fn try_write_msr(msr: u32, value: u64) -> bool {
    // SAFETY: forwarded from the caller; a fault comes back as 0.
    unsafe { try_wrmsr_raw(msr, value) != 0 }
}

pub const MSR_EFER: u32 = 0xC000_0080;
const EFER_NXE: u64 = 1 << 11;
pub const MSR_PAT: u32 = 0x277;
const CR4_PGE: u64 = 1 << 7;
const CR0_WP: u64 = 1 << 16;
const CR4_UMIP: u64 = 1 << 11;
const CR4_SMEP: u64 = 1 << 20;
const CR4_SMAP: u64 = 1 << 21;

#[derive(Clone, Copy, Debug, Default)]
pub struct Features {
    pub nx: bool,
    pub smep: bool,
    pub smap: bool,
    pub umip: bool,
    /// 1 GiB pages (PDPE1GB).
    pub huge_1g: bool,
    pub rdrand: bool,
    pub pat: bool,
    pub pge: bool,
}

impl Features {
    /// The names of what `boot` has and this doesn't, of what the kernel uses
    /// on every CPU once the boot CPU has it.
    pub fn missing_from(&self, boot: &Features) -> alloc::vec::Vec<&'static str> {
        [
            ("NX", self.nx, boot.nx),
            ("SMEP", self.smep, boot.smep),
            ("SMAP", self.smap, boot.smap),
            ("UMIP", self.umip, boot.umip),
            ("1 GiB pages", self.huge_1g, boot.huge_1g),
            ("PAT", self.pat, boot.pat),
            ("global pages", self.pge, boot.pge),
        ]
        .into_iter()
        .filter_map(|(name, own, boot)| (boot && !own).then_some(name))
        .collect()
    }
}

/// Is this a virtual CPU that says so?
pub fn hypervisor() -> bool {
    cpuid(1, 0).ecx & (1 << 31) != 0
}

pub fn features() -> Features {
    let max_ext = __cpuid_count(0x8000_0000, 0).eax;
    let ext1 = if max_ext >= 0x8000_0001 {
        __cpuid_count(0x8000_0001, 0).edx
    } else {
        0
    };
    let max_basic = __cpuid_count(0, 0).eax;
    let leaf1 = __cpuid_count(1, 0);
    let (ebx7, ecx7) = if max_basic >= 7 {
        let r = __cpuid_count(7, 0);
        (r.ebx, r.ecx)
    } else {
        (0, 0)
    };
    Features {
        nx: ext1 & (1 << 20) != 0,
        smep: ebx7 & (1 << 7) != 0,
        smap: ebx7 & (1 << 20) != 0,
        umip: ecx7 & (1 << 2) != 0,
        huge_1g: ext1 & (1 << 26) != 0,
        rdrand: leaf1.ecx & (1 << 30) != 0,
        pat: leaf1.edx & (1 << 16) != 0,
        pge: leaf1.edx & (1 << 13) != 0,
    }
}

/// What the security baseline actually turned on, for the boot log and tests.
#[derive(Clone, Copy, Debug, Default)]
pub struct Hardening {
    pub nx: bool,
    pub wp: bool,
    pub smep: bool,
    pub smap: bool,
    pub umip: bool,
}

/// Turn on every hardware protection this CPU supports. Called once on each
/// CPU during early boot, before anything else can run.
pub fn enable_hardening() -> Hardening {
    let f = features();
    let mut h = Hardening::default();

    if f.nx {
        // SAFETY: NXE is supported (CPUID) and only adds the no-execute bit meaning.
        unsafe { write_msr(MSR_EFER, read_msr(MSR_EFER) | EFER_NXE) };
        h.nx = true;
    }

    // SAFETY: CR0.WP makes the kernel respect read-only pages; paging stays on.
    unsafe { write_cr0(read_cr0() | CR0_WP) };
    h.wp = true;

    let mut cr4 = read_cr4();
    if f.smep {
        cr4 |= CR4_SMEP;
        h.smep = true;
    }
    if f.smap {
        cr4 |= CR4_SMAP;
        h.smap = true;
    }
    if f.umip {
        cr4 |= CR4_UMIP;
        h.umip = true;
    }
    // SAFETY: only bits reported as supported by CPUID are set.
    unsafe { write_cr4(cr4) };
    h
}

pub fn halt_forever() -> ! {
    loop {
        // SAFETY: disabling interrupts and halting is always valid at ring 0.
        unsafe { asm!("cli; hlt", options(nomem, nostack)) };
    }
}

/// Enable interrupts and halt until one arrives, as one step: `sti` only
/// takes effect after the next instruction, so an interrupt that became
/// pending while they were off wakes the `hlt` instead of being missed.
/// Returns with interrupts on.
pub fn enable_and_halt() {
    // SAFETY: as in interrupts_enable; halting at ring 0 is always valid.
    unsafe { asm!("sti; hlt", options(nomem, nostack)) };
}

const RFLAGS_IF: u64 = 1 << 9;

/// Disable interrupts on this CPU. Returns whether they were enabled.
pub fn interrupts_disable() -> bool {
    let flags: u64;
    // SAFETY: reading RFLAGS and clearing IF is always valid at ring 0.
    unsafe { asm!("pushfq", "pop {}", "cli", out(reg) flags, options(nomem, preserves_flags)) };
    flags & RFLAGS_IF != 0
}

/// Enable interrupts on this CPU.
pub fn interrupts_enable() {
    // SAFETY: an IDT that handles every vector is loaded before anything can
    // take a lock (arch::init_cpu runs first).
    unsafe { asm!("sti", options(nomem, nostack)) };
}

#[cfg(feature = "ktest")]
pub fn interrupts_enabled() -> bool {
    let flags: u64;
    // SAFETY: reading RFLAGS has no side effects.
    unsafe { asm!("pushfq", "pop {}", out(reg) flags, options(nomem, preserves_flags)) };
    flags & RFLAGS_IF != 0
}

/// Is the no-execute bit in force (EFER.NXE)?
pub fn nx_enabled() -> bool {
    read_msr(MSR_EFER) & EFER_NXE != 0
}

/// Switch to the page tables rooted at `root`, then flush every TLB entry,
/// global ones included, and turn on global pages if the CPU has them.
///
/// # Safety
/// The new tables must map the code running now, its stack, and
/// everything it uses next, at the same virtual addresses.
pub unsafe fn load_page_tables(root: u64) {
    let cr4 = read_cr4();
    // SAFETY: forwarded from the caller.
    unsafe { asm!("mov cr3, {}", in(reg) root, options(nostack, preserves_flags)) };
    // SAFETY: only PGE changes; clearing it flushes global entries too.
    unsafe { write_cr4(cr4 & !CR4_PGE) };
    let pge = if features().pge { CR4_PGE } else { 0 };
    // SAFETY: as above, and the CPU has it if it is set.
    unsafe { write_cr4((cr4 & !CR4_PGE) | pge) };
}

/// Flush every TLB entry on this CPU, global ones included.
pub fn flush_all() {
    // SAFETY: the tables in use, again.
    unsafe { load_page_tables(read_cr3()) };
}

/// Flush the TLB entry for one page on this CPU.
pub fn flush_page(virt: u64) {
    // SAFETY: invlpg only drops a cached translation.
    unsafe { asm!("invlpg [{}]", in(reg) virt, options(nostack, preserves_flags)) };
}

/// A hardware random number (RDRAND), or None if the CPU has no RDRAND or
/// it kept failing (the SDM suggests 10 retries).
pub fn rdrand() -> Option<u64> {
    if !features().rdrand {
        return None;
    }
    for _ in 0..10 {
        let v: u64;
        let ok: u8;
        // SAFETY: RDRAND is supported (CPUID); it only writes the operands.
        unsafe {
            asm!("rdrand {}", "setc {}", out(reg) v, out(reg_byte) ok, options(nomem, nostack))
        };
        if ok != 0 {
            return Some(v);
        }
    }
    None
}

/// MFENCE: every earlier load and store is globally visible before any
/// later one, including an MMIO write before a later WRMSR.
pub fn mfence() {
    // SAFETY: a fence has no effect beyond ordering.
    unsafe { asm!("mfence", options(nostack, preserves_flags)) };
}

/// Give all memory the types in `mtrrs` (SDM Vol. 3A 12.11.7.2: caching off,
/// caches and TLB flushed, MTRRs off, new values, flushed again, all back on).
///
/// # Safety
/// The CPU has these registers, interrupts are off, and the values are those
/// of another CPU of the machine.
pub unsafe fn write_mtrrs(mtrrs: &optimal_cpu::mtrr::Mtrrs) {
    use optimal_cpu::mtrr::DEF_TYPE;
    const CACHE_OFF: u64 = 1 << 30;
    let flush = || {
        // SAFETY: written back first, so nothing is lost.
        unsafe { asm!("wbinvd", options(nostack, preserves_flags)) };
        flush_all();
    };
    let cr0 = read_cr0();
    // SAFETY: only caching changes.
    unsafe { write_cr0(cr0 | CACHE_OFF) };
    flush();
    // SAFETY: the caller's. All memory is uncached until they are on again.
    unsafe { write_msr(DEF_TYPE, 0) };
    for &(msr, value) in &mtrrs.rest {
        // SAFETY: the caller's.
        unsafe { write_msr(msr, value) };
    }
    flush();
    // SAFETY: the caller's.
    unsafe { write_msr(DEF_TYPE, mtrrs.def_type) };
    // SAFETY: as it was.
    unsafe { write_cr0(cr0) };
}

/// Every earlier store can be seen by a CPU that is sent an interrupt after
/// this, also through an x2APIC, whose MSR writes don't wait for stores (SDM
/// Vol. 3A 11.12.3).
pub fn before_ipi() {
    // SAFETY: fences have no effect beyond ordering.
    unsafe { asm!("mfence", "lfence", options(nostack, preserves_flags)) };
}

/// CMPXCHG16B, which every x86-64 CPU since 2006 has.
pub fn has_cmpxchg16b() -> bool {
    __cpuid_count(1, 0).ecx & 1 << 13 != 0
}

/// Store 16 bytes at once, so that nothing that reads them whole ever sees
/// half of them.
///
/// # Safety
/// The CPU has the instruction ([`has_cmpxchg16b`]). `at` is 16-byte
/// aligned, mapped for reading and writing, and only written by this CPU.
pub unsafe fn store128(at: *mut [u64; 2], value: [u64; 2]) {
    // SAFETY: the caller's.
    let [mut low, mut high] = unsafe { at.read_volatile() };
    loop {
        let done: u8;
        // SAFETY: the caller's; it writes only `at`, and only `value`. RBX
        // can't be an operand (LLVM keeps it), so it is swapped in and back.
        // The others are named, as the compiler may well pick RBX for a
        // plain `reg`: for `at`, that would store to the wrong place.
        unsafe {
            asm!(
                "xchg rsi, rbx",
                "lock cmpxchg16b [rdi]",
                "mov rbx, rsi",
                "setz r8b",
                in("rdi") at,
                inout("rsi") value[0] => _,
                in("rcx") value[1],
                inout("rax") low,
                inout("rdx") high,
                out("r8b") done,
                options(nostack)
            )
        };
        if done != 0 {
            return;
        }
    }
}

pub fn rdtsc() -> u64 {
    let (lo, hi): (u32, u32);
    // SAFETY: RDTSC has no side effects (CR4.TSD is clear at ring 0 anyway).
    unsafe {
        asm!("rdtsc", out("eax") lo, out("edx") hi, options(nomem, nostack, preserves_flags))
    };
    (u64::from(hi) << 32) | u64::from(lo)
}

/// RDTSC ordered against the loads and stores around it: MFENCE then
/// LFENCE make every earlier instruction finish first (the SDM's and AMD's
/// recommended sequence; LFENCE alone does not wait for stores, and on
/// some AMD processors is not dispatch-serializing), and the LFENCE after
/// stops later loads (such as the next read of a reference clock) from
/// running before it. For calibration, where a reading must really fall
/// between the reference reads either side of it.
pub fn rdtsc_ordered() -> u64 {
    let (lo, hi): (u32, u32);
    // SAFETY: fences and RDTSC have no side effects beyond ordering.
    unsafe {
        asm!(
            "mfence",
            "lfence",
            "rdtsc",
            "lfence",
            out("eax") lo,
            out("edx") hi,
            options(nostack, preserves_flags)
        )
    };
    (u64::from(hi) << 32) | u64::from(lo)
}
