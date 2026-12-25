//! The Interrupt Descriptor Table and interrupt entry.
//!
//! All 256 vectors enter through generated stubs (see build.rs) that push a
//! uniform frame, so one Rust dispatcher sees every register. Faults the
//! kernel can't recover from end in a crash report (crate::crash).

use core::arch::{asm, global_asm};
use core::sync::atomic::{AtomicU64, Ordering};

use optimal_cpu::tables::{self, Gate, Pointer};

use super::cpu;
use crate::crash;

global_asm!(include_str!(concat!(env!("OUT_DIR"), "/isr_stubs.s")));

// Common entry: save every general-purpose register, hand the frame to Rust,
// restore and return. The CPU aligns RSP to 16 before pushing its frame, and
// the 22 quadwords pushed here keep it 16-aligned at the `call`.
global_asm!(
    ".section .text.isr, \"ax\"",
    ".global isr_common",
    "isr_common:",
    "    cld",
    "    push rax",
    "    push rbx",
    "    push rcx",
    "    push rdx",
    "    push rsi",
    "    push rdi",
    "    push rbp",
    "    push r8",
    "    push r9",
    "    push r10",
    "    push r11",
    "    push r12",
    "    push r13",
    "    push r14",
    "    push r15",
    "    mov rdi, rsp",
    "    call {dispatch}",
    "    pop r15",
    "    pop r14",
    "    pop r13",
    "    pop r12",
    "    pop r11",
    "    pop r10",
    "    pop r9",
    "    pop r8",
    "    pop rbp",
    "    pop rdi",
    "    pop rsi",
    "    pop rdx",
    "    pop rcx",
    "    pop rbx",
    "    pop rax",
    "    add rsp, 16", // vector + error code
    "    iretq",
    dispatch = sym dispatch,
);

unsafe extern "C" {
    /// First of the 256 generated entry stubs (see build.rs).
    fn isr_stub_0();
}

/// Each generated stub occupies exactly this many bytes.
pub const STUB_SIZE: u64 = 16;

/// Address of the entry stub for `vector`.
pub fn stub_address(vector: u8) -> u64 {
    isr_stub_0 as *const () as u64 + u64::from(vector) * STUB_SIZE
}

/// True if the CPU pushes an error code for this vector (Intel SDM Vol. 3A, 6.13).
pub fn has_error_code(vector: u8) -> bool {
    matches!(vector, 8 | 10..=14 | 17 | 21 | 29 | 30)
}

/// Everything saved on interrupt entry, lowest address first.
#[repr(C)]
#[derive(Debug)]
pub struct InterruptFrame {
    pub r15: u64,
    pub r14: u64,
    pub r13: u64,
    pub r12: u64,
    pub r11: u64,
    pub r10: u64,
    pub r9: u64,
    pub r8: u64,
    pub rbp: u64,
    pub rdi: u64,
    pub rsi: u64,
    pub rdx: u64,
    pub rcx: u64,
    pub rbx: u64,
    pub rax: u64,
    pub vector: u64,
    pub error_code: u64,
    pub rip: u64,
    pub cs: u64,
    pub rflags: u64,
    pub rsp: u64,
    pub ss: u64,
}

static mut IDT: [Gate; 256] = [Gate::EMPTY; 256];

pub const VEC_NMI: u64 = 2;
pub const VEC_BREAKPOINT: u64 = 3;
pub const VEC_DOUBLE_FAULT: u64 = 8;
pub const VEC_GENERAL_PROTECTION: u64 = 13;
pub const VEC_PAGE_FAULT: u64 = 14;

/// Build the IDT and load it on this CPU.
///
/// # Safety
/// Once, on the boot CPU, before any other CPU runs, with interrupts disabled
/// and the CPU's GDT loaded (the gates use its selectors and IST slots).
pub unsafe fn init() {
    let idt = &raw mut IDT;
    // SAFETY: the caller's: nothing else uses IDT yet.
    let idt = unsafe { &mut *idt };
    for (vector, gate) in (0..=255).zip(idt) {
        *gate = Gate::interrupt(stub_address(vector), tables::ist_of(vector));
    }
    // SAFETY: just built, and the caller's.
    unsafe { load() };
}

/// Load the IDT on this CPU. All CPUs share it.
///
/// # Safety
/// After [`init`], with this CPU's GDT loaded.
pub unsafe fn load() {
    let pointer = Pointer::new(&raw const IDT as u64, size_of::<[Gate; 256]>());
    // SAFETY: `pointer` describes the table, which stays.
    unsafe { asm!("lidt [{}]", in(reg) &pointer, options(readonly, nostack, preserves_flags)) };
}

/// Count of breakpoints taken, so tests can prove the handler ran and returned.
pub static BREAKPOINTS: AtomicU64 = AtomicU64::new(0);

/// Rust side of every interrupt. Called from `isr_common` with the saved frame.
extern "C" fn dispatch(frame: &mut InterruptFrame) {
    match frame.vector {
        VEC_BREAKPOINT => {
            BREAKPOINTS.fetch_add(1, Ordering::SeqCst);
        }
        VEC_GENERAL_PROTECTION if let Some(rip) = cpu::msr_recovery(frame.rip) => {
            frame.rip = rip;
        }
        // Another CPU crashed and stops this one.
        VEC_NMI if crash::elsewhere() => crash::stop_here(),
        v if v < 32 => crash::exception(frame),
        // Hardware interrupts, IPIs and anything stray (crate::irq).
        _ => crate::irq::dispatch(frame),
    }
}
