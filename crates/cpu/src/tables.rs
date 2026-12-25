//! The Global Descriptor Table, the Task State Segment and the Interrupt
//! Descriptor Table's gates (Intel SDM Vol. 3A 3.4.5, 6.14.1, 8.2.3 and 8.7).
//!
//! Long mode barely uses segmentation, but a CPU still needs code and data
//! descriptors for each privilege level, and a TSS that names the stacks of
//! the Interrupt Stack Table (IST). Loading the task register marks the TSS
//! descriptor busy, so every CPU has a GDT of its own.

/// Selector layout. Order matters for SYSCALL/SYSRET later:
/// SYSRET loads user CS from STAR+16 and user SS from STAR+8.
pub const KERNEL_CODE: u16 = 0x08;
pub const KERNEL_DATA: u16 = 0x10;
pub const USER_DATA: u16 = 0x18 | 3;
pub const USER_CODE: u16 = 0x20 | 3;
pub const TSS: u16 = 0x28;

/// IST slots (1-based, as the IDT encodes them).
pub const IST_DOUBLE_FAULT: u8 = 1;
pub const IST_NMI: u8 = 2;
pub const IST_MACHINE_CHECK: u8 = 3;
/// How many are in use.
pub const IST_STACKS: usize = 3;

/// The accessed bit, set from the start: the CPU would set it when it loads
/// the segment, and a start-up table is in memory it can't write.
const ACCESSED: u64 = 1 << 40;

/// A flat 64-bit code segment, or a data segment, for ring `dpl`.
pub const fn segment(code: bool, dpl: u64) -> u64 {
    let present = 1 << 47;
    let s = 1 << 44; // code or data, not system
    let rw = 1 << 41;
    let common = present | s | rw | ACCESSED | (dpl & 3) << 45;
    if code {
        common | 1 << 43 | 1 << 53 // executable, 64-bit
    } else {
        common
    }
}

/// A flat 4 GiB segment for the few 32-bit instructions between real mode and
/// long mode (tables of [`start_up_gdt`]).
const fn flat32(code: bool) -> u64 {
    let limit = 0xFFFF | 0xF << 48;
    let big = 1 << 54 | 1 << 55; // 32-bit, limit in pages
    let s = segment(false, 0) | limit | big;
    if code { s | 1 << 43 } else { s }
}

/// The GDT a CPU uses while it starts: the kernel's code segment, then 32-bit
/// data and code.
pub const fn start_up_gdt() -> [u64; 4] {
    [0, segment(true, 0), flat32(false), flat32(true)]
}
/// Selectors in it, besides [`KERNEL_CODE`].
pub const START_DATA32: u16 = 0x10;
pub const START_CODE32: u16 = 0x18;

#[derive(Clone, Copy, Debug)]
#[repr(C, packed(4))]
pub struct TaskState {
    _reserved0: u32,
    rsp: [u64; 3],
    _reserved1: u64,
    ist: [u64; 7],
    _reserved2: u64,
    _reserved3: u16,
    iomap_base: u16,
}

const TSS_LIMIT: u64 = size_of::<TaskState>() as u64 - 1;
const _: () = assert!(size_of::<TaskState>() == 104);

impl TaskState {
    /// `ist` holds one past the top of the stacks, slot 1 first. There is no
    /// I/O permission bitmap: user code gets no port access.
    pub const fn new(ist: [u64; IST_STACKS]) -> TaskState {
        let [one, two, three] = ist;
        TaskState {
            _reserved0: 0,
            rsp: [0; 3],
            _reserved1: 0,
            ist: [one, two, three, 0, 0, 0, 0],
            _reserved2: 0,
            _reserved3: 0,
            iomap_base: size_of::<TaskState>() as u16,
        }
    }
}

/// The two halves of an available 64-bit TSS descriptor.
pub const fn tss_descriptor(base: u64) -> [u64; 2] {
    let low = TSS_LIMIT
        | (base & 0xFF_FFFF) << 16
        | 0b1001 << 40 // 64-bit TSS, available
        | 1 << 47 // present
        | ((base >> 24) & 0xFF) << 56;
    [low, base >> 32]
}

/// A CPU's GDT, for its TSS at `tss`.
pub const fn gdt(tss: u64) -> [u64; 7] {
    let [low, high] = tss_descriptor(tss);
    [
        0,
        segment(true, 0),
        segment(false, 0),
        segment(false, 3),
        segment(true, 3),
        low,
        high,
    ]
}

/// What LGDT and LIDT read.
#[derive(Clone, Copy, Debug)]
#[repr(C, packed)]
pub struct Pointer {
    limit: u16,
    base: u64,
}

impl Pointer {
    /// For a table of `bytes` (at least 1, at most 64 KiB) at `base`.
    pub const fn new(base: u64, bytes: usize) -> Pointer {
        Pointer {
            limit: (bytes - 1) as u16,
            base,
        }
    }
}

/// One entry of the IDT.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct Gate(pub [u64; 2]);

impl Gate {
    pub const EMPTY: Gate = Gate([0; 2]);

    /// A present interrupt gate only ring 0 may call (interrupts are off on
    /// entry), on IST slot `ist`, or 0 for the stack in use.
    pub const fn interrupt(handler: u64, ist: u8) -> Gate {
        Gate([
            (handler & 0xFFFF)
                | (KERNEL_CODE as u64) << 16
                | (ist as u64 & 7) << 32
                | 0x8E << 40
                | ((handler >> 16) & 0xFFFF) << 48,
            handler >> 32,
        ])
    }
}

/// The IST slot of `vector`: faults that can strike when the current stack is
/// broken get a known-good one each.
pub const fn ist_of(vector: u8) -> u8 {
    match vector {
        2 => IST_NMI,
        8 => IST_DOUBLE_FAULT,
        18 => IST_MACHINE_CHECK,
        _ => 0,
    }
}
