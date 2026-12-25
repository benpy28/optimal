//! Time: the reference clocks, the TSC's frequency, and the choice of
//! clock.
//!
//! 1. Find the reference clocks ACPI describes: the HPET (its table) and
//!    the ACPI PM timer (the FADT). The HPET is started from whatever
//!    firmware left (optimal_time::hpet::start) and must be seen to count.
//! 2. When both exist, measure the PM timer against the HPET. The PM
//!    timer's frequency is fixed by the ACPI specification and the HPET's
//!    comes from a register, so if they disagree the HPET is not trusted.
//! 3. Pick the calibration reference (optimal_time::select::reference):
//!    the HPET, else the PM timer, else the PIT's channel 2.
//! 4. Take the TSC's frequency from CPUID when it gives it exactly (leaf
//!    15h, or a hypervisor's timing leaf), as ROADMAP 1c says, so boot
//!    spends no time on it; otherwise measure the TSC against the
//!    reference (optimal_time::calibrate), with a proven error bound.
//!    Leaf 16h's base frequency is only a last resort, and a warning.
//! 5. Pick the clock (optimal_time::select::clock).
//!
//! Every measurement runs [`measure`]: one tightest-of-eight sample at the
//! start, then a new end sample every 10 ms of the reference until the
//! bound is within [`GOAL_PPB`] or [`BOOT_WINDOW_NS`] has passed. Anything
//! odd is a warning in the boot log, never a guess.

#![allow(
    clippy::expect_used,
    reason = "older than the rule: each is a check that stops the kernel"
)]

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;
use core::sync::atomic::{AtomicU32, Ordering};

use optimal_acpi::fadt::PmTimer;
use optimal_apic::lapic;
use optimal_time::adjust::{self, BootAdjust};
use optimal_time::calibrate::{self, Estimate, Refused, Sample};
use optimal_time::counter::{self, Extend};
use optimal_time::cpuid::{self, Claimed, Source as CpuidSource};
use optimal_time::errata::{self, Deadline, Fix};
use optimal_time::freq::Freq;
use optimal_time::hpet::{self, Capabilities};
use optimal_time::lapic as lapic_timer;
use optimal_time::select::{self, Clock, HpetCheck, Reference};
use optimal_time::{pit, pm};

use crate::arch::Mmio;
use crate::arch::apic::Lapic;
use crate::arch::cpu;
use crate::arch::port::{Port, inl};
use crate::bootinfo::BootInfo;
use crate::cpus;
use crate::mm::paging;
use crate::sync::{IrqSpinLock, Once, order};

/// A measurement stops once its bound is this tight: 10 ppm, 0.86 s a
/// day. That takes tens of milliseconds against the HPET even under
/// emulation; the 10 s refinement (time::refine) improves on it over a
/// longer window without holding up boot.
pub const GOAL_PPB: u64 = 10_000;
/// At boot a measurement also stops after this long, with whatever bound
/// it reached: boot time matters more than the last few ppm, which the
/// 10 s refinement (time::refine) wins back without holding anything up.
pub const BOOT_WINDOW_NS: u64 = 100_000_000;
/// A new end sample this often.
const STEP_NS: u64 = 10_000_000;
/// A boot measurement of the TSC looser than this (1000 ppm, a millisecond
/// a second) is reported as a warning: past it, timers armed from the
/// TSC before the refinement would be visibly off. Anything tighter is a
/// good enough starting value, because the 10 s refinement (time::refine), not the
/// boot measurement, is what holds the clock to the ROADMAP's 1 ppm. In
/// nested VMs (GitHub's KVM runners) every HPET read is a slow exit, and
/// 100 ms only reaches about 100 ppm there.
pub const WARN_PPB: u64 = 1_000_000;
/// How far the PM timer may be from its nominal frequency, measured with
/// the HPET, before the HPET is distrusted: 500 ppm. Both normally come
/// from the same 14.318 MHz crystal and agree to within a few ppm; a
/// firmware that misprograms the HPET's period is off by far more.
const HPET_PM_SLACK_PPB: u64 = 500_000;
/// How far a measured TSC may be from an exact CPUID claim (leaf 15h or
/// the hypervisor's) beyond both their bounds: 200 ppm, for the
/// reference's own crystal error.
pub const CPUID_SLACK_PPB: u64 = 200_000;
/// Samples taken back to back at each end of a window; the tightest is
/// used.
const SAMPLE_TRIES: usize = 8;

/// The HPET, mapped and running.
/// Below this, an HPET read's low half cannot be from a torn read
/// ([`Hpet::counter_whole`]): 2^32 - 2^28.
const SURE_LOW: u32 = 0xF000_0000;

pub struct Hpet {
    regs: Mmio,
    pub caps: Capabilities,
    /// Comparators in use, bit n for comparator n (crate::timer takes one
    /// for timer events when the LAPIC timer cannot be used).
    claimed: AtomicU32,
}

impl Hpet {
    /// Take comparator `n`; false if it is already taken.
    pub fn claim(&self, n: u8) -> bool {
        let bit = 1u32 << n;
        self.claimed.fetch_or(bit, Ordering::SeqCst) & bit == 0
    }

    /// Give comparator `n` back.
    pub fn unclaim(&self, n: u8) {
        self.claimed.fetch_and(!(1u32 << n), Ordering::SeqCst);
    }

    /// Bit n set: comparator n is taken.
    pub fn claimed(&self) -> u32 {
        self.claimed.load(Ordering::SeqCst)
    }

    pub fn read(&self, reg: u64) -> u64 {
        self.regs.read64(reg)
    }

    pub fn write(&self, reg: u64, value: u64) {
        // SAFETY: an HPET register, with a value optimal_time::hpet produced.
        unsafe { self.regs.write64(reg, value) }
    }

    pub fn counter(&self) -> u64 {
        self.read(hpet::MAIN_COUNTER)
    }

    /// The main counter, read so that it cannot tear: an emulator that
    /// takes only 4-byte accesses (QEMU) splits a 64-bit read in two, low
    /// half first, and a carry between them gives a value 2^32 ticks too
    /// high. A torn read's low half is the one from just before the carry,
    /// so it is within a few ticks of 2^32: a read whose low half is under
    /// 2^32 - 2^28 is whole unless 2^28 ticks (2.7 s at 100 MHz, 18.7 s
    /// at 14.318 MHz) passed between its two halves. That is one read, as
    /// before, 15 times in 16. Otherwise two reads with the same high half
    /// leave no carry between the first one's high half and the second
    /// one's, so the second one is whole. (Chosen over two reads always:
    /// that doubled the cost of every HPET clock read, and a test making
    /// 200,000 of them on KVM ran past its time limit.)
    pub fn counter_whole(&self) -> u64 {
        // A 32-bit counter's high half is always 0: nothing to tear.
        if !self.caps.counter_64bit {
            return self.counter();
        }
        let mut a = self.counter();
        if (a as u32) < SURE_LOW {
            return a;
        }
        loop {
            let b = self.counter();
            if a >> 32 == b >> 32 {
                return b;
            }
            a = b;
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum PmAccess {
    Io(u16),
    /// The page with the 32-bit register, and where it is in it.
    Mem(Mmio, u64),
}

/// The ACPI PM timer.
pub struct Pm {
    access: PmAccess,
    pub bits: u32,
    pub io: bool,
    pub address: u64,
}

impl Pm {
    fn raw(&self) -> u64 {
        let v = match self.access {
            // SAFETY: the FADT names this port as the PM timer, whose
            // reads have no side effects.
            PmAccess::Io(p) => unsafe { inl(p) },
            PmAccess::Mem(m, at) => m.read32(at),
        };
        u64::from(v) & counter::mask(self.bits)
    }

    /// A reading that two neighbours confirm (optimal_time::counter::
    /// in_order), so a glitched read never reaches a calibration. Three
    /// back-to-back reads are far under 1 ms apart. `None` after 100
    /// failed tries.
    pub fn read(&self) -> Option<u64> {
        let max_step = pm::FREQ.ns_to_ticks_ceil(1_000_000);
        (0..100).find_map(|_| {
            let (a, b, c) = (self.raw(), self.raw(), self.raw());
            counter::in_order(a, b, c, self.bits, max_step).then_some(b)
        })
    }
}

/// Serialises use of PIT channel 2 and port B.
static PIT_LOCK: IrqSpinLock<()> = IrqSpinLock::new(order::PIT, ());

/// One of the PIT's ports, or port B, which opens the gate of its channel 2.
fn pit(port: u16) -> Port {
    assert!((pit::CHANNEL0..=pit::COMMAND).contains(&port) || port == pit::PORT_B);
    // SAFETY: the PIT has no access to memory, and its interrupt has a
    // handler like every other. Port B's other writable bits are the
    // speaker's and those of two error checks, which nothing relies on.
    unsafe { Port::new(port) }
}

/// Channel 2 counting from 0xFFFF in mode 0 with the speaker off. Returns
/// port B as it was, for [`pit_stop`].
pub fn pit_start() -> u8 {
    let _g = PIT_LOCK.lock();
    let b = pit(pit::PORT_B).in8();
    pit(pit::PORT_B).out8(pit::gate_open(b));
    for (port, v) in pit::START {
        pit(port).out8(v);
    }
    b
}

pub fn pit_stop(port_b: u8) {
    let _g = PIT_LOCK.lock();
    pit(pit::PORT_B).out8(pit::restore(port_b));
}

/// Arm PIT channel 0 for a one-shot of `count` periods (1 to 65,536;
/// optimal_time::oneshot::pit_count), raising ISA IRQ 0 once when it runs
/// out.
pub fn pit0_arm(count: u32) {
    let _g = PIT_LOCK.lock();
    // Channel 0's output is ISA IRQ 0, which only crate::timer unmasks, and
    // only while it owns the channel.
    for (port, v) in pit::arm0(count) {
        pit(port).out8(v);
    }
}

/// Stop PIT channel 0: mode 0 with no count written holds OUT low, so no
/// edge reaches IRQ 0 (firmware leaves it in mode 3, an 18.2 Hz square
/// wave).
pub fn pit0_disarm() {
    let _g = PIT_LOCK.lock();
    pit(pit::COMMAND).out8(pit::MODE0_CH0);
}

/// Has channel 0's armed count run out (its OUT pin, from a read-back
/// status: optimal_time::pit::out)?
pub fn pit0_out() -> bool {
    let _g = PIT_LOCK.lock();
    // The read-back command latches channel 0's status, which the next
    // channel 0 read returns; it changes neither the count nor OUT.
    pit(pit::COMMAND).out8(pit::READBACK_STATUS0);
    pit::out(pit(pit::CHANNEL0).in8())
}

/// Channel 2's count as an up-counter (16 bits).
pub fn pit_read() -> u64 {
    let _g = PIT_LOCK.lock();
    // The latch command, then the two bytes of channel 2's count.
    pit(pit::COMMAND).out8(pit::LATCH);
    let lo = pit(pit::CHANNEL2).in8();
    let hi = pit(pit::CHANNEL2).in8();
    pit::up(lo, hi)
}

/// A counter a measurement can read.
#[derive(Clone, Copy)]
pub enum Counter<'a> {
    Hpet(&'a Hpet),
    Pm(&'a Pm),
    /// Channel 2, already started with [`pit_start`].
    Pit,
    /// The TSC, frequency unknown (the target of a measurement).
    Tsc,
    /// The TSC as a reference, at this frequency (the kernel clock's).
    TscAt(Freq),
    /// The local APIC timer as an up-counter: it must be counting down
    /// in one-shot mode from u32::MAX (crate::timer arms it so).
    Lapic(Lapic),
}

impl Counter<'_> {
    pub fn bits(self) -> u32 {
        match self {
            Counter::Hpet(h) => h.caps.counter_bits(),
            Counter::Pm(p) => p.bits,
            Counter::Pit => 16,
            // The LAPIC's up-count never wraps: it stops at u32::MAX.
            Counter::Tsc | Counter::TscAt(_) | Counter::Lapic(_) => 64,
        }
    }

    pub fn raw(self) -> Option<u64> {
        match self {
            // Read whole: on an emulator that splits 64-bit accesses
            // (QEMU) a carry between the halves would read 2^32 ticks
            // high, 43 s at 100 MHz, in the clock and in every
            // measurement. One read 15 times in 16 (Hpet::counter_whole).
            // Rejected: a 32-bit read extended in software (one read, but
            // every clock read would take the narrow-counter lock).
            Counter::Hpet(h) => Some(h.counter_whole()),
            Counter::Pm(p) => p.read(),
            Counter::Pit => Some(pit_read()),
            Counter::Tsc | Counter::TscAt(_) => Some(cpu::rdtsc_ordered()),
            // None once it reaches zero: then it says nothing more.
            Counter::Lapic(l) => lapic_timer::elapsed(u32::MAX, l.read(lapic::TIMER_CURRENT)),
        }
    }

    /// The nominal frequency of a reference.
    pub fn freq(self) -> Option<Freq> {
        match self {
            Counter::Hpet(h) => Some(h.caps.freq()),
            Counter::Pm(_) => Some(pm::FREQ),
            Counter::Pit => Some(pit::FREQ),
            Counter::TscAt(f) => Some(f),
            Counter::Tsc | Counter::Lapic(_) => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Counter::Hpet(_) => "the HPET",
            Counter::Pm(_) => "the PM timer",
            Counter::Pit => "the PIT",
            Counter::Tsc | Counter::TscAt(_) => "the TSC",
            Counter::Lapic(_) => "the LAPIC timer",
        }
    }
}

/// A counter extended to 64 bits as it is read.
struct Reader<'a> {
    c: Counter<'a>,
    ext: Extend,
}

impl<'a> Reader<'a> {
    fn new(c: Counter<'a>) -> Result<Reader<'a>, String> {
        let first = c.raw().ok_or_else(|| unreadable(c))?;
        Ok(Reader {
            c,
            ext: Extend::new(c.bits(), first),
        })
    }

    fn read(&mut self) -> Result<u64, String> {
        let raw = self.c.raw().ok_or_else(|| unreadable(self.c))?;
        Ok(self.ext.update(raw))
    }
}

fn unreadable(c: Counter) -> String {
    match c {
        Counter::Lapic(_) => String::from("the LAPIC timer's count ran out"),
        c => format!("{} gave no consistent reading in 100 tries", c.name()),
    }
}

/// The tightest of [`SAMPLE_TRIES`] samples, with interrupts off.
fn sample(r: &mut Reader, t: &mut Reader) -> Result<Sample, String> {
    let were = cpu::interrupts_disable();
    let mut s = [Sample {
        before: 0,
        target: 0,
        after: 0,
    }; SAMPLE_TRIES];
    let mut res = Ok(());
    for x in s.iter_mut() {
        match (r.read(), t.read(), r.read()) {
            (Ok(before), Ok(target), Ok(after)) => {
                *x = Sample {
                    before,
                    target,
                    after,
                }
            }
            (Err(e), _, _) | (_, Err(e), _) | (_, _, Err(e)) => {
                res = Err(e);
                break;
            }
        }
    }
    if were {
        cpu::interrupts_enable();
    }
    res?;
    calibrate::tightest(&s).ok_or_else(|| format!("{} went backwards", r.c.name()))
}

/// About 2^34 TSC cycles (several seconds on any CPU this kernel runs on)
/// without the reference reaching the next step means it has stopped.
const STUCK_TSC: u64 = 1 << 34;

/// Measure `target` against `reference` (see the module documentation),
/// for at most about `max_ns` of the reference.
pub fn measure(reference: Counter, target: Counter, max_ns: u64) -> Result<Estimate, String> {
    measure_to(reference, target, GOAL_PPB, max_ns)
}

/// [`measure`], stopping once the bound is within `goal_ppb`.
pub fn measure_to(
    reference: Counter,
    target: Counter,
    goal_ppb: u64,
    max_ns: u64,
) -> Result<Estimate, String> {
    let rf = reference.freq().expect("a reference has a known frequency");
    let step = rf.ns_to_ticks_ceil(STEP_NS);
    let max = rf.ns_to_ticks_ceil(max_ns);
    let mut r = Reader::new(reference)?;
    let mut t = Reader::new(target)?;
    let s0 = sample(&mut r, &mut t)?;
    let mut next = s0.after + step;
    loop {
        // Wait, reading both counters so narrow ones never wrap unseen.
        let since = cpu::rdtsc();
        loop {
            let now = r.read()?;
            t.read()?;
            if now >= next {
                break;
            }
            if cpu::rdtsc().wrapping_sub(since) > STUCK_TSC {
                return Err(format!("{} stopped counting", reference.name()));
            }
            core::hint::spin_loop();
        }
        let s1 = sample(&mut r, &mut t)?;
        let done = s1.after - s0.before >= max;
        match calibrate::estimate(rf, s0, s1) {
            Ok(e) if e.ppb <= goal_ppb || done => return Ok(e),
            Ok(_) => {}
            // Too early to tell: keep going, unless out of time.
            Err(Refused::WindowTooShort | Refused::TargetStopped) if !done => {}
            Err(e) => {
                return Err(format!(
                    "{} against {}: {e:?}",
                    target.name(),
                    reference.name()
                ));
            }
        }
        next = s1.after + step;
    }
}

/// The TSC's frequency and where it came from.
#[derive(Clone, Copy, Debug)]
pub enum TscFreq {
    Measured(Estimate),
    /// CPUID's claim, when nothing could measure it.
    Claimed(Claimed),
}

/// What [`init`] found. When the PIT is the reference it is stopped again
/// after use: [`pit_start`] it before reading it.
pub struct Time {
    pub hpet: Option<Hpet>,
    pub hpet_check: HpetCheck,
    pub pm: Option<Pm>,
    pub reference: Option<Reference>,
    pub tsc_features: cpuid::Tsc,
    /// TSC-deadline mode exists but is off because of a processor
    /// erratum (optimal_time::errata); `tsc_features.deadline` is false.
    pub deadline_erratum: bool,
    /// The boot CPU's IA32_TSC_ADJUST as firmware left it, and what was
    /// done (optimal_time::adjust); `None` without the MSR.
    pub tsc_adjust: Option<BootAdjust>,
    pub tsc: Option<TscFreq>,
    /// The CPUs' TSCs are not in step, so it doesn't count as invariant.
    pub out_of_step: bool,
    pub clock: Option<Clock>,
    pub warnings: Vec<String>,
}

static STATE: Once<Time> = Once::new();

pub fn get() -> Option<&'static Time> {
    STATE.get()
}

impl Time {
    /// The TSC's frequency as an estimate: a measurement as it is, a
    /// CPUID claim with its rounding plus [`CPUID_SLACK_PPB`] for the
    /// crystal it came from. `None` when it is unknown, or known only from
    /// leaf 16h's base frequency.
    pub fn tsc_estimate(&self) -> Option<Estimate> {
        match self.tsc? {
            TscFreq::Measured(e) => Some(e),
            TscFreq::Claimed(c) if c.source != CpuidSource::BaseFrequency => Some(Estimate {
                freq: c.freq,
                ppb: c.resolution_ppb.saturating_add(CPUID_SLACK_PPB),
                window: 0,
            }),
            TscFreq::Claimed(_) => None,
        }
    }

    /// The reference counter in use.
    pub fn reference_counter(&self) -> Option<Counter<'_>> {
        match self.reference? {
            Reference::Hpet => self.hpet.as_ref().map(Counter::Hpet),
            Reference::PmTimer => self.pm.as_ref().map(Counter::Pm),
            Reference::Pit => Some(Counter::Pit),
        }
    }
}

fn tsc_features() -> (cpuid::Tsc, Option<Claimed>) {
    let max = cpu::cpuid(0, 0).eax;
    let l1 = cpu::cpuid(1, 0);
    let max_ext = cpu::cpuid(0x8000_0000, 0).eax;
    let ext7 = (max_ext >= 0x8000_0007).then(|| cpu::cpuid(0x8000_0007, 0).edx);
    let features = cpuid::Tsc::decode(l1.ecx, l1.edx, ext7);
    let crystal = (max >= 0x15)
        .then(|| cpu::cpuid(0x15, 0))
        .and_then(|l| cpuid::crystal(l.eax, l.ebx, l.ecx));
    let base = (max >= 0x16)
        .then(|| cpu::cpuid(0x16, 0))
        .and_then(|l| cpuid::base_frequency(l.eax));
    // The hypervisor leaves exist only when CPUID says a hypervisor is
    // present (leaf 1 ECX bit 31).
    let hv = (l1.ecx & (1 << 31) != 0)
        .then(|| cpu::cpuid(0x4000_0000, 0).eax)
        .filter(|&m| (0x4000_0010..0x5000_0000).contains(&m))
        .and_then(|_| cpuid::hypervisor(cpu::cpuid(0x4000_0010, 0).eax));
    (features, cpuid::best(crystal, hv, base))
}

/// Whether this processor's TSC-deadline mode can be trusted
/// (optimal_time::errata).
fn deadline_errata() -> Deadline {
    let l0 = cpu::cpuid(0, 0);
    let l1 = cpu::cpuid(1, 0);
    errata::deadline(
        errata::intel(l0.ebx, l0.ecx, l0.edx),
        l1.ecx & (1 << 31) != 0,
        errata::Signature::decode(l1.eax),
        || {
            const IA32_BIOS_SIGN_ID: u32 = 0x8B;
            // SAFETY: only reached on a GenuineIntel family 06h processor
            // (errata::deadline), where IA32_BIOS_SIGN_ID exists. Writing 0
            // then running CPUID leaf 01h makes it report the loaded
            // microcode's revision (SDM Vol. 3A, "Determining the
            // signature"); the write changes nothing else.
            unsafe { cpu::write_msr(IA32_BIOS_SIGN_ID, 0) };
            let _ = cpu::cpuid(1, 0);
            errata::microcode_revision(cpu::read_msr(IA32_BIOS_SIGN_ID))
        },
    )
}

fn find_hpet(info: &BootInfo, warnings: &mut Vec<String>) -> Option<Hpet> {
    let table = crate::acpi::get().as_ref().ok()?.hpet?;
    let page = table.address & !(optimal_mm::PAGE_SIZE - 1);
    let regs = match paging::map_mmio(info, page, 1) {
        Ok(m) => m.part(
            table.address - page,
            page + optimal_mm::PAGE_SIZE - table.address,
        ),
        Err(e) => {
            warnings.push(format!(
                "HPET at {:#x} could not be mapped ({e:?}); not used",
                table.address
            ));
            return None;
        }
    };
    let caps = match Capabilities::decode(regs.read64(hpet::CAPABILITIES)) {
        Ok(c) => c,
        Err(e) => {
            warnings.push(format!(
                "HPET at {:#x} is unusable ({e:?}); not used",
                table.address
            ));
            return None;
        }
    };
    let h = Hpet {
        regs,
        caps,
        claimed: AtomicU32::new(0),
    };
    let check = hpet::check_table(caps, table.comparators, table.counter_64bit);
    if let Some((t, hw)) = check.comparators {
        warnings.push(format!(
            "the ACPI HPET table says {t} comparators, the HPET has {hw}; using {hw}"
        ));
    }
    if let Some((t, hw)) = check.counter_bits {
        warnings.push(format!(
            "the ACPI HPET table says a {t}-bit counter, the HPET has {hw} bits; using {hw}"
        ));
    }
    let timers: Vec<u64> = (0..caps.comparators)
        .map(|n| h.read(hpet::timer_config(n)))
        .collect();
    let config = h.read(hpet::CONFIG);
    for (reg, v) in hpet::start(config, &timers) {
        h.write(reg, v);
    }
    // It must count: a few thousand reads take microseconds, which is
    // hundreds of ticks at 10 MHz or more.
    let a = h.counter();
    if !(0..1_000_000).any(|_| h.counter() != a) {
        warnings.push(format!(
            "the HPET at {:#x} does not count; not used",
            table.address
        ));
        return None;
    }
    Some(h)
}

fn find_pm(info: &BootInfo, warnings: &mut Vec<String>) -> Option<Pm> {
    let fadt = crate::acpi::get().as_ref().ok()?.fadt?;
    let bits = pm::bits(fadt.pm_timer_32bit);
    let pm = match fadt.pm_timer? {
        PmTimer::Io(port) => Pm {
            access: PmAccess::Io(port),
            bits,
            io: true,
            address: u64::from(port),
        },
        PmTimer::Memory(phys) => {
            let page = phys & !(optimal_mm::PAGE_SIZE - 1);
            if !phys.is_multiple_of(4) {
                warnings.push(format!(
                    "PM timer at {phys:#x} is not 4-byte aligned; not used"
                ));
                return None;
            }
            match paging::map_mmio(info, page, 1) {
                Ok(m) => Pm {
                    access: PmAccess::Mem(m, phys - page),
                    bits,
                    io: false,
                    address: phys,
                },
                Err(e) => {
                    warnings.push(format!(
                        "PM timer at {phys:#x} could not be mapped ({e:?}); not used"
                    ));
                    return None;
                }
            }
        }
    };
    match pm.read() {
        Some(a) if (0..1_000_000).any(|_| pm.read().is_some_and(|b| b != a)) => Some(pm),
        Some(_) => {
            warnings.push(format!(
                "the PM timer at {:#x} does not count; not used",
                pm.address
            ));
            None
        }
        None => {
            warnings.push(format!(
                "the PM timer at {:#x} gives no consistent reading; not used",
                pm.address
            ));
            None
        }
    }
}

/// Is PIT channel 2 there and counting? If so it is left running and
/// port B as it was is returned, for [`pit_stop`].
fn pit_works() -> Option<u8> {
    let b = pit_start();
    let a = pit_read();
    if (0..100_000).any(|_| pit_read() != a) {
        Some(b)
    } else {
        pit_stop(b);
        None
    }
}

/// Once, on the boot CPU, after ACPI and interrupts.
pub fn init(info: &'static BootInfo) -> &'static Time {
    let mut warnings = Vec::new();
    let hpet = find_hpet(info, &mut warnings);
    let pm = find_pm(info, &mut warnings);

    let hpet_check = match (&hpet, &pm) {
        (Some(h), Some(p)) => match measure(Counter::Hpet(h), Counter::Pm(p), BOOT_WINDOW_NS) {
            Ok(e) => match calibrate::agrees(e, pm::FREQ, HPET_PM_SLACK_PPB) {
                Ok(()) => HpetCheck::Agrees,
                Err(off) => {
                    warnings.push(format!(
                        "the PM timer measured with the HPET is off by {} ppm; the HPET's period register is wrong, so the HPET is not used",
                        Ppb(off.unsigned_abs())
                    ));
                    HpetCheck::Disagrees(off)
                }
            },
            Err(e) => {
                warnings.push(format!(
                    "could not check the HPET against the PM timer: {e}"
                ));
                HpetCheck::NotChecked
            }
        },
        _ => HpetCheck::NotChecked,
    };
    let hpet_trusted = hpet.is_some() && !matches!(hpet_check, HpetCheck::Disagrees(_));
    // The PIT is only touched when nothing better exists.
    let pit_port_b = if hpet.is_none() && pm.is_none() {
        pit_works()
    } else {
        None
    };
    let pit = pit_port_b.is_some();
    let reference = select::reference(hpet.is_some(), pm.is_some(), pit, hpet_check);

    let (mut tsc_features, tsc_claimed) = tsc_features();
    #[cfg(feature = "ktest")]
    let fake = fake::get(info);
    #[cfg(feature = "ktest")]
    if fake.invariant {
        tsc_features.invariant = true;
    }
    // IA32_TSC_ADJUST, before the TSC is measured: a reset moves it.
    let max_leaf = cpu::cpuid(0, 0).eax;
    let tsc_adjust = (tsc_features.present
        && max_leaf >= 7
        && adjust::supported(cpu::cpuid(7, 0).ebx))
    .then(|| {
        #[cfg(feature = "ktest")]
        if let Some(v) = fake.adjust {
            // SAFETY: the MSR exists (CPUID 07h EBX bit 1); this plays
            // firmware leaving it at `v`, before anything reads the TSC.
            unsafe { cpu::write_msr(adjust::MSR, v as u64) };
        }
        let a = adjust::boot_cpu(cpu::read_msr(adjust::MSR));
        if let BootAdjust::Reset(v) = a {
            // SAFETY: the MSR exists; nothing has read the TSC for timing
            // yet, so moving it now changes no measurement or deadline.
            unsafe { cpu::write_msr(adjust::MSR, 0) };
            warnings.push(format!(
                "firmware left IA32_TSC_ADJUST at {v} on the boot CPU, outside 0 to {}; \
                 set to 0",
                adjust::KEEP_MAX
            ));
        }
        a
    });
    let mut deadline_erratum = false;
    // Only checked when the mode exists. The boot CPU only: no other has
    // timer events until the scheduler gives it some, and it must ask there.
    if tsc_features.deadline
        && let Deadline::Erratum { sig, fix, running } = deadline_errata()
    {
        tsc_features.deadline = false;
        deadline_erratum = true;
        let need = match fix {
            Fix::Microcode(rev) => format!("fixed in microcode {rev:#x} or later"),
            _ => String::from("with no known fixed microcode for this stepping"),
        };
        warnings.push(format!(
            "TSC-deadline mode is off: family {:#x} model {:#x} stepping {} has the \
                 TSC-deadline erratum (an armed deadline can lose its interrupt after \
                 IA32_TSC_ADJUST is written), {need}; this CPU runs microcode {running:#x}. \
                 The LAPIC timer runs one-shot instead; a firmware or microcode update \
                 brings TSC-deadline mode back",
            sig.family, sig.model, sig.stepping
        ));
    }
    let mut t = Time {
        hpet,
        hpet_check,
        pm,
        reference,
        tsc_features,
        deadline_erratum,
        tsc_adjust,
        tsc: None,
        out_of_step: false,
        clock: None,
        warnings,
    };

    // An exact CPUID claim (leaf 15h, or the hypervisor's leaf) is the
    // TSC's frequency at boot without spending any time on it (ROADMAP
    // 1c); the refinement against the reference over the first 10 s
    // (time::refine) then checks it. Without one, the TSC is measured now.
    let exact = tsc_claimed.filter(|c| c.source != CpuidSource::BaseFrequency);
    // A faked claim (tests) is made from a measurement, so measure.
    #[cfg(feature = "ktest")]
    let exact = exact.filter(|_| fake.claim_ppm.is_none());
    if !tsc_features.present {
        // Nothing to do: the clock will be the HPET or the PM timer.
    } else if let Some(c) = exact {
        t.tsc = Some(TscFreq::Claimed(c));
    } else {
        let measured = match t.reference_counter() {
            Some(r) => match measure(r, Counter::Tsc, BOOT_WINDOW_NS) {
                Ok(e) => Some(e),
                Err(e) => {
                    t.warnings.push(format!("could not measure the TSC: {e}"));
                    None
                }
            },
            None => None,
        };
        t.tsc = match (measured, tsc_claimed) {
            (Some(e), _) => {
                if e.ppb > WARN_PPB {
                    t.warnings.push(format!(
                        "the TSC could only be measured to within {} ppm",
                        Ppb(e.ppb)
                    ));
                }
                Some(TscFreq::Measured(e))
            }
            (None, Some(c)) => {
                t.warnings.push(format!(
                    "the TSC frequency is CPUID's {} ({}), unverified",
                    Mhz(c.freq),
                    source_name(c.source)
                ));
                Some(TscFreq::Claimed(c))
            }
            (None, None) => {
                t.warnings
                    .push(String::from("the TSC frequency is unknown"));
                None
            }
        };
    }
    if let Some(b) = pit_port_b {
        pit_stop(b);
    }
    #[cfg(feature = "ktest")]
    if let Some(ppm) = fake.claim_ppm {
        t.tsc = fake::claim(&t, ppm).map(TscFreq::Claimed);
    }
    // A TSC counts as calibrated when it was measured or an exact CPUID
    // claim gave its frequency (not leaf 16h's base frequency alone).
    let calibrated = t.tsc_estimate().is_some();
    // The other CPUs start here, because the TSC can only be the clock if
    // theirs are in step with this one's.
    let hz = t.tsc_estimate().map(|e| e.freq.hz_rounded());
    if cpus::start(info, hz) == cpus::Step::Out {
        t.tsc_features.invariant = false;
        t.out_of_step = true;
        t.warnings.push(String::from(
            "the CPUs' TSCs are not in step, so the TSC is not used as steady",
        ));
    }
    t.clock = select::clock(
        calibrated,
        t.tsc_features.invariant,
        hpet_trusted,
        t.pm.is_some(),
    );
    match t.clock {
        Some(Clock::TscNotInvariant) => t.warnings.push(String::from(
            "the only clock is a TSC that is not invariant; time may drift with CPU power states",
        )),
        None => t.warnings.push(String::from("no clock at all")),
        _ => {}
    }
    STATE.set(t)
}

/// ppb shown as ppm with one decimal, rounded up (it is a bound).
pub struct Ppb(pub u64);

impl core::fmt::Display for Ppb {
    fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
        let tenths = self.0.div_ceil(100);
        write!(f, "{}.{}", tenths / 10, tenths % 10)
    }
}

/// A frequency in MHz to the hertz.
pub struct Mhz(pub Freq);

impl core::fmt::Display for Mhz {
    fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
        let hz = self.0.hz_rounded();
        write!(f, "{}.{:06} MHz", hz / 1_000_000, hz % 1_000_000)
    }
}

pub fn source_name(s: CpuidSource) -> &'static str {
    match s {
        CpuidSource::Crystal => "leaf 15h",
        CpuidSource::Hypervisor => "hypervisor leaf",
        CpuidSource::BaseFrequency => "leaf 16h base frequency",
    }
}

pub fn report(t: &Time) {
    let mut line = String::from("time: reference ");
    match t.reference {
        Some(Reference::Hpet) => {
            let h = t.hpet.as_ref().expect("the HPET reference exists");
            let _ = write!(
                line,
                "hpet {} ({}-bit, {} comparators)",
                Mhz(h.caps.freq()),
                h.caps.counter_bits(),
                h.caps.comparators
            );
        }
        Some(Reference::PmTimer) => {
            let p = t.pm.as_ref().expect("the PM timer reference exists");
            let _ = write!(
                line,
                "pm-timer ({} {:#x}, {}-bit)",
                if p.io { "io" } else { "mem" },
                p.address,
                p.bits
            );
        }
        Some(Reference::Pit) => line.push_str("pit"),
        None => line.push_str("none"),
    }
    line.push_str("; tsc ");
    match t.tsc {
        Some(TscFreq::Measured(e)) => {
            let _ = write!(
                line,
                "{} +/-{} ppm over {} ms",
                Mhz(e.freq),
                Ppb(e.ppb),
                t.reference_counter()
                    .and_then(|r| r.freq())
                    .map_or(0, |f| f.ticks_to_ns(e.window) / 1_000_000)
            );
        }
        Some(TscFreq::Claimed(c)) => {
            let _ = write!(line, "{} (CPUID {})", Mhz(c.freq), source_name(c.source));
        }
        None if !t.tsc_features.present => line.push_str("none"),
        None => line.push_str("unknown"),
    }
    if t.tsc_features.present {
        let _ = write!(
            line,
            ", {}invariant, {}",
            if t.out_of_step {
                "not in step on all CPUs, not "
            } else if t.tsc_features.invariant {
                ""
            } else {
                "not "
            },
            if t.tsc_features.deadline {
                "TSC-deadline"
            } else if t.deadline_erratum {
                "TSC-deadline off (erratum)"
            } else {
                "no TSC-deadline"
            }
        );
    }
    let _ = write!(
        line,
        "; clock {}; {} warnings",
        match t.clock {
            Some(Clock::Tsc) => "tsc",
            Some(Clock::Hpet) => "hpet",
            Some(Clock::PmTimer) => "pm-timer",
            Some(Clock::TscNotInvariant) => "tsc (not invariant)",
            None => "none",
        },
        t.warnings.len()
    );
    crate::println!("{line}");
    for w in &t.warnings {
        crate::println!("time: warning: {w}");
    }
    match t.tsc_adjust {
        None if t.tsc_features.present => crate::println!("tsc-adjust: not supported"),
        None => {}
        Some(BootAdjust::Zero) => crate::println!("tsc-adjust: boot CPU 0"),
        Some(BootAdjust::Kept(v)) => {
            crate::println!("tsc-adjust: boot CPU {v} from firmware, kept")
        }
        Some(BootAdjust::Reset(v)) => {
            crate::println!("tsc-adjust: boot CPU {v} from firmware, set to 0")
        }
    }
}

pub mod refine;
pub mod watchdog;

#[cfg(feature = "ktest")]
pub mod fake;

#[cfg(feature = "ktest")]
mod tests;
