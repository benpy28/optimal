//! Optimal kernel.
//!
//! Boot order: serial (so we can report anything), CPU tables and exception
//! handling, hardware protections, memory, the screen, the devices, then
//! whatever the command line asks for: the normal boot, the in-kernel test
//! suite, or a deliberate crash test.

#![no_std]
#![no_main]
// A test that fails is meant to panic, and a test's own accesses are one
// story each.
#![cfg_attr(
    feature = "ktest",
    allow(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::indexing_slicing,
        clippy::multiple_unsafe_ops_per_block,
        reason = "test build"
    )
)]

extern crate alloc;

mod acpi;
mod arch;
mod backtrace;
mod boot;
mod bootinfo;
mod clock;
mod console;
mod cpus;
mod crash;
mod crashtest;
mod dma;
mod drift;
mod iommu;
mod irq;
#[cfg(feature = "ktest")]
mod ktest;
mod limine;
mod microcode;
mod mm;
mod pci;
mod random;
mod serial;
mod sync;
#[cfg(feature = "ktest")]
mod tests;
mod time;
mod timer;

use core::panic::PanicInfo;
use core::sync::atomic::{AtomicU64, Ordering};

/// The line CI looks for to decide the kernel booted.
pub const BOOT_OK: &str = "OPTIMAL: kernel booted";

/// The timestamp counter when the bootloader jumped to the kernel.
static ENTERED: AtomicU64 = AtomicU64::new(0);

#[unsafe(no_mangle)]
extern "C" fn kmain() -> ! {
    ENTERED.store(arch::cpu::rdtsc(), Ordering::Relaxed);
    serial::init();
    random::init();
    // SAFETY: first thing on the boot CPU: only the serial port has been set
    // up, which stores no address.
    unsafe { mm::image::relocate(kmain_in_place) }
}

/// Boot from the kernel's own address on.
extern "C" fn kmain_in_place() -> ! {
    // Firmware or the bootloader may have left the port in mid-line.
    serial::write_byte(b'\r');
    serial::write_byte(b'\n');
    crate::println!("Optimal kernel {}", env!("CARGO_PKG_VERSION"));

    // SAFETY: first thing on the boot CPU, interrupts are still disabled.
    let hardening = unsafe { arch::init_boot_cpu() };
    crate::println!(
        "cpu: tables loaded; NX {} WP {} SMEP {} SMAP {} UMIP {}",
        on(hardening.nx),
        on(hardening.wp),
        on(hardening.smep),
        on(hardening.smap),
        on(hardening.umip)
    );

    assert!(
        boot::BASE_REVISION.is_supported(),
        "bootloader does not support the Limine base revision we need"
    );
    if let Some(info) = boot::BOOTLOADER_INFO.get() {
        crate::println!("bootloader: {} {}", info.name(), info.version());
    }
    let info = bootinfo::capture();
    console::found(info);
    report_memory(info);
    if let Some(name) = boot::arg(info.cmdline(), "crashtest") {
        crashtest::run_early(name);
    }
    // SAFETY: once, on the boot CPU, after the frame allocator is up; kmain
    // keeps nothing on this stack that kmain_on_own_tables needs.
    unsafe { mm::paging::build_and_switch(info, kmain_on_own_tables) }
}

/// The rest of boot, on the kernel's own page tables and boot stack.
extern "C" fn kmain_on_own_tables() -> ! {
    let info = bootinfo::get();
    mm::paging::finish_switch();
    console::moved(info);
    arch::percpu::boot()
        .stacks
        .set(mm::paging::Stacks::boot(arch::boot_ist()));
    let reclaimed = mm::frames::reclaim_bootloader_memory(info);
    mm::heap::init(random::number());
    console::init(info);
    let l = mm::paging::layout();
    crate::println!(
        "paging: own tables on; kernel W^X by section, direct map {}, {} pages; {} KiB of bootloader memory reclaimed",
        if l.nx {
            "no-execute"
        } else {
            "without NX (CPU has none)"
        },
        if l.huge_1g { "1 GiB" } else { "2 MiB" },
        reclaimed / 1024
    );
    random::report();
    // Addresses are only printed in test builds, so normal boot logs don't
    // give KASLR away.
    #[cfg(feature = "ktest")]
    crate::println!(
        "kaslr: kernel {:#x} direct map {:#x} boot stack {:#x}",
        l.kernel_virt,
        l.direct_map,
        l.boot_stack_top
    );
    // Before anything is decided from the CPU's features or its microcode
    // revision (the timer's erratum check, and later the mitigations).
    microcode::report(&microcode::init(info));
    acpi::report(acpi::init(info));
    #[cfg(feature = "ktest")]
    if let Some(words) = boot::arg(info.cmdline(), "irqdirt") {
        irq::dirt::apply(info, words);
    }
    irq::report(irq::init(info));
    cpus::reset_others();
    let t = time::init(info);
    time::report(t);
    cpus::report(|ticks| t.tsc_estimate().map_or(0, |e| e.freq.ticks_to_ns(ticks)));
    clock::init(t);
    let found = pci::init(info);
    pci::report(found);
    pci::acs::report(found, pci::acs::init(found));
    iommu::report(iommu::init(info));
    let quiet = dma::init(info);
    dma::report(quiet);
    iommu::report_blocking(iommu::block(info, quiet));
    iommu::poll_faults();
    dma::ports::init(found);
    iommu::storm::init();
    // After the IOMMUs: until interrupts go through them no pin or message
    // is in use, so none has to be moved while it is. The HPET's message
    // also depends on what they do.
    timer::report(timer::init(t));
    report_ready();
    // With a faked CPUID claim the clock runs wrong until the refinement
    // replaces it, so the tests start after it (crate::time::fake).
    #[cfg(feature = "ktest")]
    if time::fake::current().claim_ppm.is_some() && !time::refine::wait(time::refine::WAIT_NS) {
        panic!("the refinement did not finish");
    }
    // With a faked TSC fault the tests run after the watchdog has dealt
    // with it, so the whole suite runs on the clock it fell back to (or,
    // for a fault under its limit, on the TSC it left alone).
    #[cfg(feature = "ktest")]
    if time::fake::current().fault.is_some() {
        time::watchdog::tests::wait_for_the_fault();
    }

    let cmdline = info.cmdline();
    #[cfg(feature = "ktest")]
    if let Some(count) = boot::arg(cmdline, "jitter") {
        random::dump(count);
    }
    if let Some(name) = boot::arg(cmdline, "crashtest") {
        crashtest::run(name);
    }

    #[cfg(feature = "ktest")]
    if boot::arg(cmdline, "hotplug").is_some() {
        dma::swap::run();
    }
    #[cfg(feature = "ktest")]
    if boot::arg(cmdline, "faultstorm").is_some() {
        iommu::edu::storm();
    }
    #[cfg(feature = "ktest")]
    if let Some(what) = boot::arg(cmdline, "hostile") {
        iommu::hostile::run(what);
    }
    // `boots=1` is for scripts/boots-test.py, which wants many short boots.
    #[cfg(feature = "ktest")]
    if boot::arg(cmdline, "boots").is_none() {
        ktest::run_all();
    }

    crate::println!("{BOOT_OK}");
    if let Some(seconds) = boot::arg(cmdline, "drift") {
        drift::run(seconds);
    }
    idle();
}

/// Nothing to run yet: wait for interrupts (the timer's events, which
/// run the clock's 10 s refinement and then its watchdog), and report
/// each of those as it has news. With no interrupt controller in use,
/// just halt.
fn idle() -> ! {
    if irq::controllers().is_none() {
        arch::cpu::halt_forever();
    }
    loop {
        iommu::poll_faults();
        dma::ports::poll();
        // Checked with interrupts off, then enabled and halted in one
        // step, so news that arrives in between still wakes us.
        arch::cpu::interrupts_disable();
        let refined = time::refine::finished();
        if refined && !time::refine::reported() || time::watchdog::pending() {
            arch::cpu::interrupts_enable();
            if refined {
                time::refine::report();
            }
            time::watchdog::report();
            continue;
        }
        if !iommu::storm::rest() {
            arch::cpu::interrupts_enable();
            continue;
        }
        arch::cpu::enable_and_halt();
    }
}

/// Microseconds since the bootloader jumped to the kernel, once the timestamp
/// counter's rate is known.
fn since_entry_us() -> Option<u128> {
    let ticks = arch::cpu::rdtsc().saturating_sub(ENTERED.load(Ordering::Relaxed));
    let hz = time::get()?.tsc_estimate()?.freq.hz_rounded().max(1);
    Some(u128::from(ticks) * 1_000_000 / u128::from(hz))
}

/// The `kernel ready` event of design/benchmarks.md: everything boot sets up
/// is set up, and the first task could start.
fn report_ready() {
    match since_entry_us() {
        Some(us) => {
            crate::println!(
                "kernel ready: {}.{:03} ms after entry",
                us / 1000,
                us % 1000
            );
        }
        None => crate::println!("kernel ready: the timestamp counter's rate is unknown"),
    }
}

fn on(b: bool) -> &'static str {
    if b { "on" } else { "unsupported" }
}

fn report_memory(info: &bootinfo::BootInfo) {
    let usable: u64 = info
        .memory_map()
        .iter()
        .filter(|e| e.kind == bootinfo::Kind::Usable)
        .map(|e| e.len)
        .sum();
    crate::println!(
        "memory: {} MiB usable in {} map entries",
        usable / (1024 * 1024),
        info.memory_map().len()
    );
    let s = mm::frames::init(info);
    crate::println!(
        "frames: {} MiB free in {} zone(s), {} KiB of allocator metadata",
        s.free_bytes / (1024 * 1024),
        s.zones,
        s.metadata_bytes / 1024
    );
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    crash::begin();
    #[cfg(feature = "ktest")]
    if let Some(test) = ktest::current_name() {
        crate::println!("KTEST FAIL {test}");
    }
    crate::println!("OPTIMAL: KERNEL PANIC: {info}");
    crash::which_cpu();
    backtrace::print_here();
    arch::cpu::halt_forever();
}
