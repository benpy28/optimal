//! Moves the kernel to an address of its own choosing (KASLR), first thing.
//!
//! Limine loads the image somewhere in the top 2 GiB, which leaves room for
//! about a thousand places. This maps the same memory a second time, at one
//! of about 260,000 places in [`REGION`], points the image's relocations
//! there and goes on at the new address. It runs before anything has stored
//! an address of the image, so nothing is left that points to the old one.
//! The old mapping goes with Limine's page tables
//! (`paging::build_and_switch`).

use core::sync::atomic::{AtomicU64, Ordering};

use crate::arch::cpu;
use crate::{boot, random};

/// PML4 slot of the image, and its addresses.
const SLOT: usize = 482;
pub const REGION: (u64, u64) = (0xffff_f100_0000_0000, 0xffff_f180_0000_0000);

/// Where linker.ld puts the image, which its relocations count from.
const LINKED_AT: u64 = 0xffff_ffff_8000_0000;

const MIB2: u64 = 2 << 20;
const PRESENT: u64 = 1;
const WRITABLE: u64 = 1 << 1;
const BIG: u64 = 1 << 7;
const ADDRESS: u64 = 0x000f_ffff_ffff_f000;
const R_X86_64_RELATIVE: u64 = 8;

/// One entry of .rela.dyn.
#[repr(C)]
struct Relocation {
    at: u64,
    kind: u64,
    addend: u64,
}

#[repr(C, align(4096))]
struct Table([AtomicU64; 512]);

/// The two levels of tables between Limine's top-level one and its lowest
/// ones for the image. Used until the kernel has its own.
static DIRECTORY_POINTERS: Table = Table([const { AtomicU64::new(0) }; 512]);
static DIRECTORY: Table = Table([const { AtomicU64::new(0) }; 512]);

/// Where Limine had put the image.
pub static LOADED_AT: AtomicU64 = AtomicU64::new(0);

unsafe extern "C" {
    // Linker-defined: only the addresses matter.
    static __kernel_start: u8;
    static __text_end: u8;
    static __relro_start: u8;
    static __kernel_end: u8;
    static __rela_start: Relocation;
    static __rela_end: Relocation;
}

/// Address of a linker symbol, read with `lea` so the compiler can't
/// assume two different symbols have different addresses (they can be
/// equal: a section's end is the next one's start).
macro_rules! symbol_address {
    ($sym:ident) => {{
        let a: u64;
        // SAFETY: only computes the symbol's address; reads nothing.
        unsafe {
            core::arch::asm!("lea {}, [rip + {}]", out(reg) a, sym $sym, options(nomem, nostack, preserves_flags))
        };
        a
    }};
}
pub(super) use symbol_address;

/// Where the image starts now.
pub fn start() -> u64 {
    symbol_address!(__kernel_start)
}

/// Whether `address` is in the kernel's code.
pub fn is_code(address: u64) -> bool {
    (start()..symbol_address!(__text_end)).contains(&address)
}

/// Moves the image and goes on in `next` there, on the same stack.
///
/// # Safety
/// Once, on the boot CPU, on Limine's page tables, with interrupts off, before
/// anything has stored an address of a function or a static.
#[allow(
    clippy::expect_used,
    reason = "nothing to go on with, and the serial port is up to say so"
)]
pub unsafe fn relocate(next: extern "C" fn() -> !) -> ! {
    let hhdm = boot::HHDM
        .get()
        .expect("bootloader gave no direct-map offset")
        .offset;
    let physical = boot::EXECUTABLE_ADDRESS
        .get()
        .expect("bootloader gave no kernel address")
        .physical;
    assert!(cpu::read_cr4() & 1 << 12 == 0, "5-level paging is on");
    let old = start();
    LOADED_AT.store(old, Ordering::Relaxed);
    let of = |table: &Table| core::ptr::from_ref(table) as u64 - old + physical;
    // SAFETY: Limine's tables are RAM its direct map covers, and nobody else
    // changes them.
    let entry = |table: u64, index: u64| unsafe {
        AtomicU64::from_ptr((hhdm + (table & ADDRESS) + 8 * (index % 512)) as *mut u64)
    };
    let below = |table: u64, index: u64| {
        let e = entry(table, index).load(Ordering::Relaxed);
        assert!(
            e & PRESENT != 0 && e & BIG == 0,
            "unexpected page tables from the bootloader"
        );
        e
    };

    // Limine's lowest tables stay: the new directory points to them, 2 MiB
    // at a time, so each page keeps its permissions.
    let first = old / MIB2;
    let steps = (symbol_address!(__kernel_end) - 1) / MIB2 - first + 1;
    let place = random::place(steps).expect("the kernel is too big to place");
    let top = cpu::read_cr3();
    for (i, slot) in (first..first + steps).zip(DIRECTORY.0.iter().skip(place.first as usize)) {
        let directory = below(below(top, i >> 18), i >> 9);
        slot.store(
            entry(directory, i).load(Ordering::Relaxed),
            Ordering::Relaxed,
        );
    }
    let link = PRESENT | WRITABLE;
    if let Some(slot) = DIRECTORY_POINTERS.0.get(place.gib as usize) {
        slot.store(of(&DIRECTORY) | link, Ordering::Relaxed);
    }
    let unused = entry(top, SLOT as u64).swap(of(&DIRECTORY_POINTERS) | link, Ordering::Release);
    assert!(
        unused == 0,
        "the bootloader uses the kernel's part of the address space"
    );

    let new = REGION.0 + place.offset() + old % MIB2;
    let relocations = (symbol_address!(__rela_start), symbol_address!(__rela_end));
    let count = (relocations.1 - relocations.0) as usize / size_of::<Relocation>();
    // SAFETY: the linker script puts the symbols around the table.
    let table = unsafe { core::slice::from_raw_parts(relocations.0 as *const Relocation, count) };
    let writable = symbol_address!(__relro_start) - old..symbol_address!(__kernel_end) - old - 7;
    assert!(
        table.iter().all(
            |r| r.kind == R_X86_64_RELATIVE && writable.contains(&r.at.wrapping_sub(LINKED_AT))
        ),
        "a relocation of another kind, or of something read-only"
    );

    // SAFETY: the image is mapped at `new` as it is at `old`, and every
    // relocated place is in it and writable (linker.ld). From the first one
    // on, code can't use anything that is relocated, so it is assembly until
    // the jump. `next` never returns, so the addresses of old code on the
    // stack aren't used.
    unsafe {
        core::arch::asm!(
            "2:",
            "cmp {r}, {end}",
            "jae 3f",
            "mov rax, [{r}]",
            "mov rcx, [{r} + 16]",
            "add rcx, {slide}",
            "mov [rax + {slide}], rcx",
            "add {r}, 24",
            "jmp 2b",
            "3:",
            "and rsp, -16",
            "xor ebp, ebp",
            "call {next}",
            "ud2",
            in("rax") 0,
            in("rcx") 0,
            r = in(reg) relocations.0,
            end = in(reg) relocations.1,
            slide = in(reg) new.wrapping_sub(LINKED_AT),
            next = in(reg) next as usize as u64 - old + new,
            options(noreturn),
        )
    }
}
