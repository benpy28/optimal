//! Crashes: one report, from the CPU that crashed first, with every other CPU
//! stopped (design/drivers.md, "Boot log and crash report").

use core::sync::atomic::{AtomicU32, Ordering};

use crate::arch::idt::{InterruptFrame, VEC_DOUBLE_FAULT, VEC_PAGE_FAULT, has_error_code};
use crate::arch::{cpu, percpu};
use crate::{cpus, println, serial};

const NOBODY: u32 = u32::MAX;
/// The index of the CPU that crashed first.
static CRASHED: AtomicU32 = AtomicU32::new(NOBODY);

/// This CPU has crashed: stop the others, and print to the report from here
/// on. If another CPU crashed first, this one stops instead. A second crash
/// while reporting one goes on in the same report.
pub fn begin() {
    let me = percpu::this().index;
    match CRASHED.compare_exchange(NOBODY, me, Ordering::AcqRel, Ordering::Acquire) {
        Ok(_) => cpus::stop_others(),
        Err(first) if first == me => {}
        Err(_) => stop_here(),
    }
    crate::console::crash();
}

/// Has another CPU crashed? Then this one has to stop: whatever the other
/// one was changing stays half changed.
pub fn elsewhere() -> bool {
    let first = CRASHED.load(Ordering::Acquire);
    first != NOBODY && first != percpu::this().index
}

/// Has any CPU crashed, this one too?
pub fn begun() -> bool {
    CRASHED.load(Ordering::Relaxed) != NOBODY
}

/// Stop this CPU for good, because of a crash on another.
pub fn stop_here() -> ! {
    percpu::this().stopped.store(true, Ordering::Release);
    cpu::halt_forever();
}

/// A line that names the CPU, if there is more than one.
pub fn which_cpu() {
    if cpus::all().len() > 1 {
        let me = percpu::this();
        println!("on CPU {} (APIC ID {})", me.index, me.apic_id());
    }
}

pub fn exception_name(vector: u64) -> &'static str {
    match vector {
        0 => "#DE divide error",
        1 => "#DB debug",
        2 => "NMI",
        3 => "#BP breakpoint",
        4 => "#OF overflow",
        5 => "#BR bound range exceeded",
        6 => "#UD invalid opcode",
        7 => "#NM device not available",
        8 => "#DF double fault",
        10 => "#TS invalid TSS",
        11 => "#NP segment not present",
        12 => "#SS stack-segment fault",
        13 => "#GP general protection fault",
        14 => "#PF page fault",
        16 => "#MF x87 floating-point error",
        17 => "#AC alignment check",
        18 => "#MC machine check",
        19 => "#XM SIMD floating-point error",
        20 => "#VE virtualization exception",
        21 => "#CP control protection",
        28 => "#HV hypervisor injection",
        29 => "#VC VMM communication",
        30 => "#SX security exception",
        32..=255 => "unexpected interrupt",
        _ => "reserved exception",
    }
}

pub fn exception(f: &InterruptFrame) -> ! {
    begin();
    // It may have been in the middle of a line.
    serial::write_byte(b'\r');
    serial::write_byte(b'\n');
    println!(
        "OPTIMAL: EXCEPTION {} (vector {})",
        exception_name(f.vector),
        f.vector
    );
    which_cpu();
    if f.vector < 32 && has_error_code(f.vector as u8) {
        println!("error code {:#x}", f.error_code);
    }
    if (f.vector == VEC_PAGE_FAULT || f.vector == VEC_DOUBLE_FAULT)
        && let Some(stack) = percpu::this().guard_page_of(cpu::read_cr2())
    {
        println!("kernel stack overflow: the fault is in the {stack} stack's guard page");
    }
    if f.vector == VEC_PAGE_FAULT {
        let e = f.error_code;
        println!(
            "page fault at {:#018x}: {} {} in {} mode{}{}",
            cpu::read_cr2(),
            if e & 1 != 0 {
                "protection violation"
            } else {
                "page not present"
            },
            if e & (1 << 4) != 0 {
                "on instruction fetch"
            } else if e & 2 != 0 {
                "on write"
            } else {
                "on read"
            },
            if e & 4 != 0 { "user" } else { "kernel" },
            if e & 8 != 0 { ", reserved bit set" } else { "" },
            if e & (1 << 5) != 0 {
                ", protection key"
            } else {
                ""
            },
        );
    }
    println!(
        "rip {:#018x}  cs {:#06x}  rflags {:#010x}",
        f.rip, f.cs, f.rflags
    );
    println!("rsp {:#018x}  ss {:#06x}", f.rsp, f.ss);
    println!(
        "rax {:#018x}  rbx {:#018x}  rcx {:#018x}",
        f.rax, f.rbx, f.rcx
    );
    println!(
        "rdx {:#018x}  rsi {:#018x}  rdi {:#018x}",
        f.rdx, f.rsi, f.rdi
    );
    println!(
        "rbp {:#018x}  r8  {:#018x}  r9  {:#018x}",
        f.rbp, f.r8, f.r9
    );
    println!(
        "r10 {:#018x}  r11 {:#018x}  r12 {:#018x}",
        f.r10, f.r11, f.r12
    );
    println!(
        "r13 {:#018x}  r14 {:#018x}  r15 {:#018x}",
        f.r13, f.r14, f.r15
    );
    println!(
        "cr0 {:#018x}  cr3 {:#018x}  cr4 {:#018x}",
        cpu::read_cr0(),
        cpu::read_cr3(),
        cpu::read_cr4()
    );
    crate::backtrace::print_from(f.rip, f.rbp);
    println!("OPTIMAL: system halted");
    cpu::halt_forever();
}
