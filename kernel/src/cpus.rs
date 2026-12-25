//! The other CPUs: starting them, what they do until there is a scheduler,
//! and stopping them after a crash.
//!
//! 1. [`reset_others`], as soon as the local APIC works, sends every CPU the
//!    MADT lists an INIT. That stops whatever the firmware left it doing, and
//!    the 10 ms it needs pass while the boot CPU measures its clocks.
//! 2. [`start`], before the clock is chosen, starts them one at a time: a
//!    stack, tables and per-CPU data; the start-up page
//!    (crate::arch::start_up); then, on the new CPU ([`setup`]), microcode,
//!    memory types, its local APIC, and whether its time-stamp counter is in
//!    step. One at a time, so that no thread of a core runs anything while
//!    another loads the core's microcode, and only one is on the start-up page.
//! 3. Each then waits for interrupts, and for [`run_on`].
//!
//! A CPU that doesn't come in time, or that is less than the boot CPU, is
//! left out with a warning; the kernel runs on those it has.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::Ordering;

use optimal_apic::lapic::Ipi;
use optimal_apic::vectors;
use optimal_cpu::start::{self, Choice, Stage};
use optimal_cpu::step::Bounds;

use crate::arch::cpu;
use crate::arch::percpu::{self, PerCpu};
use crate::arch::start_up::Page;
use crate::bootinfo::{BootInfo, Kind};
use crate::irq;
use crate::mm::frames;
use crate::mm::paging::{self, Stacks};
use crate::sync::Once;

#[cfg(feature = "ktest")]
mod fake;
pub mod setup;
pub mod shootdown;
#[cfg(feature = "ktest")]
mod tests;

use setup::Shared;

/// Every CPU the kernel has tried to start, the boot CPU first.
static ALL: Once<Vec<&'static PerCpu>> = Once::new();

/// Every CPU that has a [`PerCpu`], running or not; the boot CPU first. Empty
/// until [`start`].
pub fn all() -> &'static [&'static PerCpu] {
    ALL.get().map_or(&[], |all| all)
}

/// The other CPUs that run the kernel's code.
pub fn others() -> impl Iterator<Item = &'static PerCpu> {
    let me = percpu::this().index;
    all()
        .iter()
        .copied()
        .filter(move |c| c.index != me && c.progress.running())
}

/// Send `ipi` from this CPU. False if there is no local APIC to send it with,
/// or it didn't.
fn send(ipi: Ipi) -> bool {
    percpu::this().apic_on.load(Ordering::Acquire)
        && irq::controllers().is_some_and(|c| c.lapic.send(ipi))
}

// ---------------------------------------------------------------------------
// Starting.

struct Reset {
    choice: Choice,
    /// The time-stamp counter when the last INIT was sent.
    at: u64,
}
static RESET: Once<Reset> = Once::new();

/// Send every other CPU an INIT. Once, on the boot CPU, after crate::irq::init.
pub fn reset_others() {
    let Some(c) = irq::controllers() else {
        return;
    };
    let boot = percpu::boot();
    boot.found_apic(c.lapic_id);
    let x2apic = matches!(c.mode, optimal_apic::base::Mode::X2Apic);
    let choice = irq::madt().map_or_else(Choice::default, |madt| {
        start::choose(&madt.cpus, c.lapic_id, x2apic)
    });
    for c in &choice.start {
        send(Ipi::init(c.apic_id));
    }
    RESET.set(Reset {
        choice,
        at: cpu::rdtsc(),
    });
}

/// How the other CPUs' time-stamp counters compare with the boot CPU's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// There is no other CPU, or no time-stamp counter.
    Alone,
    /// Every CPU's is within this many ticks.
    Within(u64),
    /// At least one is not in step, and could not be put right.
    Out,
}

pub struct Report {
    /// CPUs the MADT lists as enabled, the boot CPU included.
    pub listed: usize,
    pub step: Step,
    /// CPUs that were given the boot CPU's memory types.
    pub copied_mtrrs: usize,
    pub warnings: Vec<String>,
}
static REPORT: Once<Report> = Once::new();

/// Waits on the boot CPU, by its time-stamp counter.
#[derive(Clone, Copy)]
struct Ticks {
    hz: u64,
}

impl Ticks {
    fn of(self, ns: u64) -> u64 {
        (u128::from(self.hz) * u128::from(ns) / 1_000_000_000) as u64
    }

    fn ns(self, ticks: u64) -> u64 {
        let ns = u128::from(ticks) * 1_000_000_000 / u128::from(self.hz.max(1));
        u64::try_from(ns).unwrap_or(u64::MAX)
    }

    /// Until `done`, for `ns` at most since `from`. Whether it was.
    fn wait(self, from: u64, ns: u64, mut done: impl FnMut() -> bool) -> bool {
        loop {
            if done() {
                return true;
            }
            if cpu::rdtsc().wrapping_sub(from) > self.of(ns) {
                return false;
            }
            patience();
        }
    }
}

/// Once per turn of a loop that waits for another CPU outside a lock.
pub fn patience() {
    if crate::crash::elsewhere() {
        crate::crash::stop_here();
    }
    core::hint::spin_loop();
    shootdown::answer();
}

/// Start every other CPU. Once, on the boot CPU, after [`reset_others`],
/// before the clock is chosen. `tsc_hz` is the time-stamp counter's rate, if
/// it is known.
pub fn start(info: &'static BootInfo, tsc_hz: Option<u64>) -> Step {
    let mut warnings = Vec::new();
    let mut step = Step::Alone;
    let listed = match RESET.get() {
        // Without its rate, one no CPU reaches: every wait is long enough.
        Some(r) => {
            let ticks = Ticks {
                hz: tsc_hz.unwrap_or(10_000_000_000),
            };
            step = start_all(info, r, ticks, &mut warnings);
            1 + r.choice.start.len() + r.choice.unreachable.len()
        }
        None => 1,
    };
    if ALL.get().is_none() {
        ALL.set(Vec::from([percpu::boot()]));
    }
    let copied = |c: &&&PerCpu| {
        let found = setup::found(c);
        found.is_some_and(|f| f.copied_mtrrs)
    };
    REPORT.set(Report {
        listed,
        step,
        copied_mtrrs: all().iter().filter(copied).count(),
        warnings,
    });
    step
}

fn start_all(
    info: &'static BootInfo,
    reset: &Reset,
    ticks: Ticks,
    warnings: &mut Vec<String>,
) -> Step {
    for id in &reset.choice.unreachable {
        warnings.push(format!(
            "CPU with APIC ID {id:#x} left out: only x2APIC mode can reach it"
        ));
    }
    if reset.choice.start.is_empty() {
        return Step::Alone;
    }
    let usable = |from, to| {
        info.memory_map()
            .iter()
            .any(|e| e.kind == Kind::Usable && e.base <= from && to <= e.base + e.len)
    };
    let Some([code, root]) = start::low_pages(usable) else {
        warnings.push(String::from(
            "no free memory below 640 KiB to start other CPUs in",
        ));
        return Step::Alone;
    };
    let mut cpus = Vec::from([percpu::boot()]);
    for (index, c) in (1..).zip(&reset.choice.start) {
        let Some(stacks) = Stacks::new() else {
            warnings.push(format!(
                "no memory for the stacks of CPU {index} and those after it"
            ));
            break;
        };
        let new: &'static PerCpu = Box::leak(Box::new(PerCpu::new(index, c.apic_id, Stage::Off)));
        new.stacks.set(stacks);
        cpus.push(new);
    }
    let shared = Shared::new(info, cpus.len());

    // After the stacks: these tables have the kernel's half as it is now, and
    // the stacks may have been the first thing in their part of it.
    let Some(tables) = paging::start_up_tables(root, code) else {
        warnings.push(String::from(
            "no memory for the other CPUs' start-up tables",
        ));
        return Step::Alone;
    };
    let cpus = ALL.set(cpus);

    // SAFETY: the page is usable memory below 1 MiB, which nothing else in
    // the kernel takes (crate::mm::LOW_MEMORY_END); the direct map covers it;
    // the tables were made for it just now.
    let mut page = unsafe { Page::write(code, frames::phys_to_virt(code), root) };
    ticks.wait(reset.at, start::INIT_NS, || false);

    let mut step = Step::Alone;
    for (new, who) in cpus.iter().skip(1).zip(&reset.choice.start) {
        match start_one(new, &mut page, shared, ticks) {
            Ok(found) => {
                let name = format!("CPU {} (APIC ID {:#x})", new.index, who.apic_id);
                step = worse(step, found, &name, warnings);
            }
            Err(why) => warnings.push(format!(
                "CPU {} (APIC ID {:#x}) left out: {why}",
                new.index, who.apic_id
            )),
        }
    }
    // Every CPU is past the start-up page, or stopped by an INIT.
    page.erase();
    paging::free_start_up_tables(tables);
    step
}

/// Take in what one CPU found out about itself.
fn worse(step: Step, found: &setup::Found, name: &str, warnings: &mut Vec<String>) -> Step {
    warnings.extend(found.warnings.iter().map(|w| format!("{name}: {w}")));
    match (step, found.clock) {
        (Step::Out, _) => Step::Out,
        (s, None) => s,
        (s, Some(b)) if b.in_step() => match s {
            Step::Within(w) => Step::Within(w.max(b.off_by())),
            _ => Step::Within(b.off_by()),
        },
        (_, Some(Bounds { forth, back })) => {
            warnings.push(format!(
                "{name}: its time-stamp counter is between {} and {forth} ticks ahead of the \
                 boot CPU's and stays so; the kernel does not keep time with it",
                back.wrapping_neg()
            ));
            Step::Out
        }
    }
}

fn start_one(
    new: &'static PerCpu,
    page: &mut Page,
    shared: &'static Shared,
    ticks: Ticks,
) -> Result<&'static setup::Found, String> {
    let id = new.apic_id();
    let stack = new.stacks.get().map_or(0, Stacks::top);
    page.next(setup::enter, core::ptr::from_ref(new) as u64, stack);
    new.progress.go(Stage::Off, Stage::Called);

    let called = cpu::rdtsc();
    let call = Ipi::start_up(id, start::vector(page.phys()));
    #[cfg(feature = "ktest")]
    let send = |ipi| fake::deaf(new) || send(ipi);
    if !send(call) {
        // It may have gone out all the same, so on to giving it up.
        crate::println!("cpus: the start-up interrupt to APIC ID {id:#x} was not reported sent");
    }
    if !ticks.wait(called, start::AGAIN_NS, || page.begun() != 0) {
        send(call);
    }
    let entered = ticks.wait(called, start::ENTER_NS, || {
        new.progress.stage() != Stage::Called || page.begun() == 2
    });
    if !entered || page.begun() == 2 {
        // It may arrive this very moment; whoever is first decides.
        if new.progress.go(Stage::Called, Stage::GivenUp) {
            // Back to waiting, wherever it is, so the page is free again.
            let from = cpu::rdtsc();
            send(Ipi::init(id));
            ticks.wait(from, start::INIT_NS, || false);
            return Err(String::from(match page.begun() {
                0 => "it did not answer",
                2 => "it has no no-execute pages, and the boot CPU has",
                _ => "it answered but did not reach the kernel",
            }));
        }
    }

    if shared.has_tsc {
        shared.compare_clocks(new, ticks);
    }
    let from = cpu::rdtsc();
    ticks.wait(from, start::SETUP_NS, || {
        !matches!(new.progress.stage(), Stage::Entered)
    });
    if new.progress.go(Stage::Entered, Stage::Refused) {
        return Err(String::from("it did not finish setting itself up"));
    }
    match (new.progress.stage(), shared.found(new)) {
        (Stage::Online, Some(Ok(found))) => Ok(found),
        (_, Some(Err(why))) => Err(why.clone()),
        _ => Err(String::from("it stopped")),
    }
}

/// CPUs that are part of the system.
pub fn online() -> usize {
    all()
        .iter()
        .filter(|c| c.progress.stage() == Stage::Online)
        .count()
}

pub fn report(ns: impl Fn(u64) -> u64) {
    let Some(r) = REPORT.get() else {
        return;
    };
    let clocks = match r.step {
        Step::Alone => String::new(),
        Step::Within(ticks) => format!("; time-stamp counters in step within {} ns", ns(ticks)),
        Step::Out => String::from("; time-stamp counters NOT in step"),
    };
    crate::println!(
        "cpus: {} of {} online{clocks}; {} warnings",
        online(),
        r.listed,
        r.warnings.len()
    );
    if r.copied_mtrrs > 0 {
        crate::println!(
            "cpus: memory types (MTRRs) copied from the boot CPU to {} others",
            r.copied_mtrrs
        );
    }
    for w in &r.warnings {
        crate::println!("cpus: warning: {w}");
    }
}

// ---------------------------------------------------------------------------
// Running.

/// What a CPU does when there is nothing to do.
pub fn idle() -> ! {
    let me = percpu::this();
    loop {
        // Checked with interrupts off, then enabled and halted in one step,
        // so work that arrives in between still wakes us.
        cpu::interrupts_disable();
        let work = me.work.lock().take();
        match work {
            Some(work) => {
                cpu::interrupts_enable();
                work();
                me.worked.fetch_add(1, Ordering::Release);
            }
            None => cpu::enable_and_halt(),
        }
    }
}

/// Have `cpu`, another one, run `work` once it is idle, with interrupts on.
/// Returns how many it will then have finished (`PerCpu::worked`). One at a
/// time: until there is a scheduler this is for tests.
pub fn run_on(cpu: &PerCpu, work: fn()) -> u64 {
    let mut slot = cpu.work.lock();
    assert!(slot.is_none(), "CPU {} has work waiting", cpu.index);
    let done = cpu.worked.load(Ordering::Acquire) + 1;
    *slot = Some(work);
    drop(slot);
    send(Ipi::fixed(cpu.apic_id(), vectors::WAKE));
    done
}

/// Stop every other CPU, wherever it is, and wait for that as long as a second
/// at most. For a crash: they never run again.
pub fn stop_others() {
    for c in others() {
        send(Ipi::nmi(c.apic_id()));
    }
    let from = cpu::rdtsc();
    while others().any(|c| !c.stopped.load(Ordering::Acquire))
        // At 4 GHz; a slower CPU takes longer over it.
        && cpu::rdtsc().wrapping_sub(from) < 4_000_000_000
    {
        core::hint::spin_loop();
    }
}
