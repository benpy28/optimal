//! What a new CPU does, from the start-up page to waiting for work.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use optimal_cpu::mtrr::Mtrrs;
use optimal_cpu::start::Stage;
use optimal_cpu::step::{ATTEMPTS, Bounds, Meeting, enough};
use optimal_time::adjust;

use super::Ticks;
use crate::arch;
use crate::arch::cpu::{self, Features};
use crate::arch::percpu::PerCpu;
use crate::bootinfo::BootInfo;
use crate::sync::Once;
use crate::{irq, microcode};

/// What the boot CPU tells the others, and what they tell it.
pub struct Shared {
    info: &'static BootInfo,
    features: Features,
    pub has_tsc: bool,
    /// The boot CPU's IA32_TSC_ADJUST, if it has one.
    adjust: Option<u64>,
    mtrrs: Option<Mtrrs>,
    microcode: Option<microcode::Running>,
    /// By CPU index.
    each: Vec<Each>,
}

struct Each {
    meetings: [Meeting; ATTEMPTS],
    found: Once<Result<Found, String>>,
}

/// What a CPU found out about itself.
pub struct Found {
    /// Its memory types had to be copied from the boot CPU.
    pub copied_mtrrs: bool,
    /// How its time-stamp counter compares with the boot CPU's.
    pub clock: Option<Bounds>,
    pub warnings: Vec<String>,
}

static SHARED: Once<Shared> = Once::new();

/// What `of` found out about itself, if it is part of the system.
pub fn found(of: &PerCpu) -> Option<&'static Found> {
    SHARED.get()?.found(of)?.as_ref().ok()
}

fn has_tsc() -> bool {
    cpu::cpuid(1, 0).edx & (1 << 4) != 0
}

/// This CPU's time-stamp counter, and what can move it.
pub(super) struct Clock;

impl Clock {
    pub(super) fn read(&self) -> u64 {
        cpu::rdtsc_ordered()
    }

    /// IA32_TSC_ADJUST, if there is one.
    pub(super) fn adjust(&self) -> Option<u64> {
        (cpu::cpuid(0, 0).eax >= 7 && adjust::supported(cpu::cpuid(7, 0).ebx))
            .then(|| cpu::read_msr(adjust::MSR))
    }

    pub(super) fn set_adjust(&self, to: u64) {
        if self.adjust().is_some() {
            // SAFETY: the MSR exists, and nothing on this CPU uses its
            // counter yet.
            unsafe { cpu::write_msr(adjust::MSR, to) };
        }
    }
}

#[cfg(not(feature = "ktest"))]
fn own_clock() -> Clock {
    Clock
}
#[cfg(feature = "ktest")]
use super::fake::own_clock;

fn mtrrs() -> Option<Mtrrs> {
    (cpu::cpuid(1, 0).edx & (1 << 12) != 0).then(|| Mtrrs::read(cpu::read_msr))
}

impl Shared {
    /// On the boot CPU, for `count` CPUs with itself.
    pub fn new(info: &'static BootInfo, count: usize) -> &'static Shared {
        SHARED.set(Shared {
            info,
            features: cpu::features(),
            has_tsc: has_tsc(),
            adjust: own_clock().adjust(),
            mtrrs: mtrrs(),
            microcode: microcode::running(),
            each: (0..count)
                .map(|_| Each {
                    meetings: [const { Meeting::new() }; ATTEMPTS],
                    found: Once::new(),
                })
                .collect(),
        })
    }

    fn each(&self, of: &PerCpu) -> Option<&Each> {
        self.each.get(of.index as usize)
    }

    pub fn found(&self, of: &PerCpu) -> Option<&Result<Found, String>> {
        self.each(of)?.found.get()
    }

    /// The boot CPU's side of [`in_step`].
    pub(super) fn compare_clocks(&self, new: &PerCpu, ticks: Ticks) {
        let there = || {
            super::patience();
            new.progress.stage() == Stage::Entered
        };
        for m in self.each(new).iter().flat_map(|e| &e.meetings) {
            let from = cpu::rdtsc();
            let patience = ticks.of(optimal_cpu::start::SETUP_NS);
            let met = m.boot(
                cpu::rdtsc_ordered,
                |rounds, b| {
                    let spent = cpu::rdtsc().wrapping_sub(from);
                    enough(rounds, ticks.ns(spent), ticks.ns(b.off_by()))
                },
                || there() && cpu::rdtsc().wrapping_sub(from) < patience,
            );
            if met.is_none_or(Bounds::in_step) {
                return;
            }
        }
    }
}

/// Where the start-up page goes on, with the address of this CPU's PerCpu, on
/// its stack.
pub extern "C" fn enter(this: u64) -> ! {
    // SAFETY: crate::cpus::start_one passes a PerCpu, and they are never freed.
    let this: &'static PerCpu = unsafe { &*(this as *const PerCpu) };
    let ist = this.stacks.get().map_or([0; 3], |s| s.ist());
    // SAFETY: first thing on this CPU, whose stacks those are.
    unsafe { arch::init_other_cpu(this, ist) };
    #[cfg(feature = "ktest")]
    super::fake::dawdle(this);
    if !this.progress.go(Stage::Called, Stage::Entered) {
        // Given up: an INIT is on its way.
        cpu::halt_forever();
    }
    let Some(shared) = SHARED.get() else {
        cpu::halt_forever();
    };
    let found = set_up(this, shared);
    let fit = found.is_ok();
    if let Some(each) = shared.each(this) {
        each.found.set(found);
    }
    let to = if fit { Stage::Online } else { Stage::Refused };
    if !this.progress.go(Stage::Entered, to) || !fit {
        cpu::halt_forever();
    }
    cpu::interrupts_enable();
    super::idle();
}

/// Make this CPU like the boot CPU, or say why it can't be.
fn set_up(this: &'static PerCpu, shared: &Shared) -> Result<Found, String> {
    let mut warnings = Vec::new();
    #[cfg(feature = "ktest")]
    super::fake::get_stuck(this);

    // First: it may change what the CPU says it has.
    if let Some(w) = microcode::load_here(shared.info, shared.microcode) {
        warnings.push(w);
    }

    // The kernel's page tables, and later its mitigations, count on what the
    // boot CPU has.
    let missing = cpu::features().missing_from(&shared.features);
    if !missing.is_empty() {
        return Err(format!(
            "it lacks {}, which the boot CPU has",
            missing.join(", ")
        ));
    }

    let mut copied_mtrrs = false;
    if let Some(boot) = &shared.mtrrs {
        match mtrrs() {
            Some(own) if own.agrees(boot) => {}
            Some(own) if own.same_shape(boot) => {
                // SAFETY: the boot CPU's, for the same registers; interrupts
                // are off.
                unsafe { cpu::write_mtrrs(boot) };
                if !mtrrs().is_some_and(|now| now.agrees(boot)) {
                    return Err(String::from(
                        "its memory types (MTRRs) differ from the boot CPU's and can't be changed",
                    ));
                }
                // Software emulation clears them at every INIT; real
                // firmware has no reason to leave them different.
                copied_mtrrs = true;
                if !cpu::hypervisor() {
                    warnings.push(String::from(
                        "the firmware left its memory types (MTRRs) unlike the boot CPU's; \
                         copied those",
                    ));
                }
            }
            _ => {
                return Err(String::from(
                    "it has other memory type registers (MTRRs) than the boot CPU",
                ));
            }
        }
    }

    let id = this.apic_id();
    let controllers = irq::controllers().ok_or("no local APIC")?;
    irq::join(controllers, id)?;
    this.found_apic(id);

    let clock = shared
        .has_tsc
        .then(|| in_step(this, shared, &mut warnings))
        .flatten();
    Ok(Found {
        copied_mtrrs,
        clock,
        warnings,
    })
}

/// Compare this CPU's time-stamp counter with the boot CPU's, and put it right
/// if it has the register for it: first with the boot CPU's value, in case the
/// firmware changed one of them, then by what is measured. A small
/// difference between the registers is left alone when the counters agree:
/// that is how firmware lines up sockets (optimal_time::adjust).
fn in_step(this: &PerCpu, shared: &Shared, warnings: &mut Vec<String>) -> Option<Bounds> {
    let own = own_clock();
    let waiting = || {
        super::patience();
        this.progress.stage() == Stage::Entered
    };
    let found = own.adjust();
    let mut first = None;
    let mut last = None;
    for (n, m) in (0..).zip(shared.each(this).iter().flat_map(|e| &e.meetings)) {
        let bounds = m.other(|| own.read(), waiting)?;
        last = Some(bounds);
        if bounds.in_step() {
            break;
        }
        first.get_or_insert(bounds);
        let (Some(now), Some(boot)) = (own.adjust(), shared.adjust) else {
            continue;
        };
        own.set_adjust(if n == 0 && now != boot {
            boot
        } else {
            now.wrapping_add_signed(bounds.correction())
        });
    }
    if let Some(first) = first
        && last.is_some_and(Bounds::in_step)
    {
        warnings.push(format!(
            "its time-stamp counter was between {} and {} ticks ahead of the boot CPU's; put in \
             step (IA32_TSC_ADJUST {} to {})",
            first.back.wrapping_neg(),
            first.forth,
            found.unwrap_or(0) as i64,
            own.adjust().unwrap_or(0) as i64
        ));
    }
    last
}
