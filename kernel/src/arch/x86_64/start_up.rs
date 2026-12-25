//! The code another CPU starts in: from real mode, on a page below 1 MiB, to
//! long mode and the kernel's code (Intel SDM Vol. 3A 9.4.4 and 10.8.5). What
//! to do when is in crate::cpus.
//!
//! The page holds the code and, from [`PARAMETERS`] on, what it needs to know.
//! It is mapped at its own address only in the start-up page tables, read-only
//! and executable; the boot CPU writes it through the direct map. So once
//! paging is on nothing here may write to it, and there is no stack until the
//! CPU has its own.

use core::arch::global_asm;
use core::mem::offset_of;

use optimal_cpu::tables::{START_CODE32, START_DATA32, start_up_gdt};

use super::cpu;

const PARAMETERS: usize = 0xE00;

/// The code below knows these offsets.
#[repr(C)]
struct Parameters {
    /// Set to 1 as the CPU's first act, and to 2 if it can't go on because it
    /// has no NX.
    begun: u32, // 0x00
    code64: [u32; 2], // 0x04: offset, selector
    gdt: [u16; 4],    // 0x0C: limit, base
    code32: [u32; 2], // 0x14: offset, selector
    root: u32,        // 0x1C: the start-up page tables, below 4 GiB
    efer: u32,        // 0x20
    cr0: u32,         // 0x24
    stack: u64,       // 0x28: one past its top
    entry: u64,       // 0x30
    argument: u64,    // 0x38
    table: [u64; 4],  // 0x40: the GDT
}
const _: () = {
    assert!(offset_of!(Parameters, begun) == 0);
    assert!(offset_of!(Parameters, code32) == 0x14);
    assert!(offset_of!(Parameters, stack) == 0x28);
    assert!(offset_of!(Parameters, table) == 0x40);
};

unsafe extern "C" {
    static start_up_begin: u8;
    static start_up_32: u8;
    static start_up_64: u8;
    static start_up_end: u8;
}

// Entered with CS = page >> 4 and IP = 0, interrupts off. EDI holds the page's
// address from the first lines on.
global_asm!(
    ".section .text.start_up, \"ax\"",
    ".global start_up_begin",
    ".global start_up_32",
    ".global start_up_64",
    ".global start_up_end",
    ".code16",
    "start_up_begin:",
    "    cli",
    "    cld",
    "    mov ax, cs",
    "    mov ds, ax",
    "    movzx edi, ax",
    "    shl edi, 4",
    "    mov dword ptr [0xE00], 1",
    "    lgdt [0xE0C]",
    "    mov eax, cr0",
    "    or al, 1",
    "    mov cr0, eax",
    "    .byte 0x66, 0xFF, 0x2E", // jmp far, 32-bit offset, at [0xE14]
    "    .word 0xE14",
    ".code32",
    "start_up_32:",
    "    mov ax, 0x10",
    "    mov ds, ax",
    "    mov ss, ax",
    "    test dword ptr [edi + 0xE20], 0x800", // EFER.NXE wanted?
    "    jz 2f",
    "    mov eax, 0x80000001",
    "    cpuid",
    "    test edx, 0x100000",
    "    jz 3f",
    "2:",
    "    mov eax, 0x20", // PAE and nothing else
    "    mov cr4, eax",
    "    mov eax, [edi + 0xE1C]",
    "    mov cr3, eax",
    "    mov ecx, 0xC0000080",
    "    mov eax, [edi + 0xE20]",
    "    xor edx, edx",
    "    wrmsr",
    "    mov eax, [edi + 0xE24]",
    "    mov cr0, eax",
    "    jmp fword ptr [edi + 0xE04]",
    "3:",
    "    mov dword ptr [edi + 0xE00], 2",
    "4:",
    "    cli",
    "    hlt",
    "    jmp 4b",
    ".code64",
    "start_up_64:",
    "    mov edi, edi", // the high halves are undefined after the switch
    "    mov rsp, [rdi + 0xE28]",
    "    mov rax, [rdi + 0xE30]",
    "    mov rdi, [rdi + 0xE38]",
    "    xor ebp, ebp",
    "    call rax",
    "    ud2",
    "start_up_end:",
    ".text",
);

/// The start-up page, while the kernel starts CPUs.
pub struct Page {
    phys: u64,
    at: *mut u8,
}

/// The entry point in the kernel, and what it is given.
pub type Entry = extern "C" fn(u64) -> !;

impl Page {
    /// Write the code to the page at `phys`, which the direct map has at
    /// `virt`. `root` is the start-up page tables' top level.
    ///
    /// # Safety
    /// The page is the caller's, below 1 MiB, and `virt` maps it writable.
    /// `root` is below 4 GiB, maps `phys` at itself, executable, and
    /// everything of the kernel where the running tables have it.
    pub unsafe fn write(phys: u64, virt: u64, root: u64) -> Page {
        let begin = &raw const start_up_begin;
        let offset = |of: *const u8| of as u64 - begin as u64;
        let len = offset(&raw const start_up_end) as usize;
        assert!(len <= PARAMETERS && root >> 32 == 0);
        let at = virt as *mut u8;
        // SAFETY: the caller's page.
        unsafe { at.write_bytes(0, 4096) };
        // SAFETY: the symbols are around the code above, which fits.
        unsafe { at.copy_from_nonoverlapping(begin, len) };
        let table = phys + PARAMETERS as u64 + offset_of!(Parameters, table) as u64;
        // The boot CPU's mode, without what stops caching or belongs to a
        // task switch: PE, MP, ET, NE, WP, AM and PG.
        let cr0 = cpu::read_cr0() & 0x8005_0033;
        let long = 1 << 8;
        let nx = if cpu::nx_enabled() { 1 << 11 } else { 0 };
        let parameters = Parameters {
            begun: 0,
            code64: [(phys + offset(&raw const start_up_64)) as u32, 8],
            gdt: [4 * 8 - 1, table as u16, (table >> 16) as u16, 0],
            code32: [
                (phys + offset(&raw const start_up_32)) as u32,
                u32::from(START_CODE32),
            ],
            root: root as u32,
            efer: long | nx,
            cr0: cr0 as u32,
            stack: 0,
            entry: 0,
            argument: 0,
            table: start_up_gdt(),
        };
        const _: () = assert!(START_DATA32 == 0x10);
        let page = Page { phys, at };
        // SAFETY: inside the caller's page, and aligned.
        unsafe { page.parameters().write_volatile(parameters) };
        page
    }

    fn parameters(&self) -> *mut Parameters {
        self.at.wrapping_add(PARAMETERS).cast()
    }

    pub fn phys(&self) -> u64 {
        self.phys
    }

    /// The next CPU to start calls `entry(argument)` on the stack that ends
    /// at `stack`.
    pub fn next(&mut self, entry: Entry, argument: u64, stack: u64) {
        self.put(offset_of!(Parameters, entry), entry as *const () as u64);
        self.put(offset_of!(Parameters, argument), argument);
        self.put(offset_of!(Parameters, stack), stack);
        self.put(offset_of!(Parameters, begun), 0u32);
    }

    fn put<T>(&mut self, field: usize, value: T) {
        let at = self.at.wrapping_add(PARAMETERS + field).cast::<T>();
        // SAFETY: a field of the parameters in our page, and no CPU is there.
        unsafe { at.write_volatile(value) };
    }

    /// 0 until the CPU is in the page; 2 if it has no NX and stopped.
    pub fn begun(&self) -> u32 {
        // It is the first field.
        // SAFETY: our page; the CPU writes these 4 bytes at once.
        unsafe { self.parameters().cast::<u32>().read_volatile() }
    }

    /// Nobody will start again: leave nothing executable behind.
    pub fn erase(self) {
        // SAFETY: our page, and no CPU is in it.
        unsafe { self.at.write_bytes(0, 4096) };
    }
}
