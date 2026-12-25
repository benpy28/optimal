//! The part of the Limine boot protocol the kernel uses, written from its
//! specification (base revision 3).
//!
//! A request is a structure in the image that starts with four magic words.
//! The bootloader finds it, and before it jumps to the kernel it stores the
//! address of its answer in it. The answers are in bootloader-reclaimable
//! memory, reached through the bootloader's page tables: `crate::bootinfo`
//! copies what the kernel needs, and nothing here may be called after the
//! kernel has switched to its own tables.

use core::ffi::{CStr, c_char};
use core::ptr::NonNull;
use core::sync::atomic::{AtomicPtr, AtomicU64};

const MAGIC: [u64; 2] = [0xc7b1dd30df4c8b88, 0x0a82e883a194f07b];

/// An answer the protocol defines.
///
/// # Safety
/// `ID` names the request whose answer has exactly this layout from response
/// revision 0 on, and for which `MORE` is what follows the request's header.
pub unsafe trait Answer: Sized + 'static {
    const ID: [u64; 2];
    const REVISION: u64 = 0;
}

#[repr(C, align(8))]
pub struct Request<A: Answer, const MORE: usize = 0> {
    id: [u64; 4],
    revision: u64,
    answer: AtomicPtr<A>,
    more: [u64; MORE],
}

impl<A: Answer, const MORE: usize> Request<A, MORE> {
    pub const fn new(more: [u64; MORE]) -> Self {
        Request {
            id: [MAGIC[0], MAGIC[1], A::ID[0], A::ID[1]],
            revision: A::REVISION,
            answer: AtomicPtr::new(core::ptr::null_mut()),
            more,
        }
    }

    /// The answer, if the bootloader gave one.
    pub fn get(&self) -> Option<&'static A> {
        // Volatile: nothing in the kernel writes it, so the compiler could
        // otherwise take it to be null for good.
        // SAFETY: the static's own field.
        let answer = unsafe { self.answer.as_ptr().read_volatile() };
        // SAFETY: null, or the address of an `A` (the trait's contract) that
        // the bootloader stored before the kernel ran and nothing writes.
        unsafe { answer.as_ref() }
    }
}

/// Asks for a base revision of the protocol. A bootloader that has it sets
/// the last word to 0.
#[repr(C, align(8))]
pub struct BaseRevision {
    magic: [u64; 2],
    revision: AtomicU64,
}

impl BaseRevision {
    pub const fn new(revision: u64) -> Self {
        BaseRevision {
            magic: [0xf9562b2d5c95a6c8, 0x6a7b384944536bdc],
            revision: AtomicU64::new(revision),
        }
    }
    pub fn is_supported(&self) -> bool {
        // SAFETY: the static's own field; volatile as in `Request::get`.
        unsafe { self.revision.as_ptr().read_volatile() == 0 }
    }
}

pub const START_MARKER: [u64; 4] = [
    0xf6b8f4b39de7d1ae,
    0xfab91a6940fcb9cf,
    0x785c6ed015d3e316,
    0x181e920a7852b9d9,
];
pub const END_MARKER: [u64; 2] = [0xadc0e0531bb10d03, 0x9572709f31764c62];

/// A pointer in an answer: null, or valid for the types the protocol says.
type Ptr<T> = *const T;

fn text(s: Ptr<c_char>) -> &'static CStr {
    if s.is_null() {
        return c"";
    }
    // SAFETY: the protocol's strings end in a NUL and live as long as the
    // answers (the module's comment).
    unsafe { CStr::from_ptr(s) }
}

/// `count` pointers to `T`s, as the protocol gives lists.
fn list<T: 'static>(count: u64, first: Ptr<Ptr<T>>) -> impl ExactSizeIterator<Item = &'static T> {
    let count = if first.is_null() { 0 } else { count as usize };
    let first = if count == 0 {
        NonNull::dangling()
    } else {
        // SAFETY: not null, as just checked.
        unsafe { NonNull::new_unchecked(first.cast_mut().cast::<&'static T>()) }
    };
    // SAFETY: the protocol says `first` points to `count` pointers, each to
    // a `T`, and all of it lives as long as the answers.
    unsafe { core::slice::from_raw_parts(first.as_ptr(), count) }
        .iter()
        .copied()
}

#[repr(C)]
pub struct BootloaderInfo {
    revision: u64,
    name: Ptr<c_char>,
    version: Ptr<c_char>,
}
// SAFETY: laid out as in the specification, "Bootloader Info Feature".
unsafe impl Answer for BootloaderInfo {
    const ID: [u64; 2] = [0xf55038d8e2a1202f, 0x279426fcf5f59740];
}
impl BootloaderInfo {
    pub fn name(&self) -> &'static str {
        text(self.name).to_str().unwrap_or("?")
    }
    pub fn version(&self) -> &'static str {
        text(self.version).to_str().unwrap_or("?")
    }
}

#[repr(C)]
pub struct Cmdline {
    revision: u64,
    cmdline: Ptr<c_char>,
}
// SAFETY: laid out as in the specification, "Executable Command Line
// Feature".
unsafe impl Answer for Cmdline {
    const ID: [u64; 2] = [0x4b161536e598651e, 0xb390ad4a2f1f303a];
}
impl Cmdline {
    pub fn text(&self) -> &'static CStr {
        text(self.cmdline)
    }
}

#[repr(C)]
pub struct Hhdm {
    revision: u64,
    pub offset: u64,
}
// SAFETY: laid out as in the specification, "HHDM Feature".
unsafe impl Answer for Hhdm {
    const ID: [u64; 2] = [0x48dcf1cb8ad2b852, 0x63984e959a98244b];
}

#[repr(C)]
pub struct Framebuffers {
    revision: u64,
    count: u64,
    first: Ptr<Ptr<Framebuffer>>,
}
// SAFETY: laid out as in the specification, "Framebuffer Feature".
unsafe impl Answer for Framebuffers {
    const ID: [u64; 2] = [0x9d5827dcd881dd75, 0xa3148604f6fab11b];
}
impl Framebuffers {
    pub fn iter(&self) -> impl ExactSizeIterator<Item = &'static Framebuffer> {
        list(self.count, self.first)
    }
}

pub const MEMORY_MODEL_RGB: u8 = 1;

/// The fields every response revision has.
#[repr(C)]
pub struct Framebuffer {
    pub address: u64,
    pub width: u64,
    pub height: u64,
    pub pitch: u64,
    pub bpp: u16,
    pub memory_model: u8,
    pub red_mask_size: u8,
    pub red_mask_shift: u8,
    pub green_mask_size: u8,
    pub green_mask_shift: u8,
    pub blue_mask_size: u8,
    pub blue_mask_shift: u8,
}

pub const PAGING_4_LEVEL: u64 = 0;

#[repr(C)]
pub struct PagingMode {
    revision: u64,
    pub mode: u64,
}
// SAFETY: laid out as in the specification, "Paging Mode Feature". The
// request goes on with the mode, the highest and the lowest accepted.
unsafe impl Answer for PagingMode {
    const ID: [u64; 2] = [0x95c1a0edab0944cb, 0xa4e5cb3842f7488a];
    const REVISION: u64 = 1;
}

#[repr(C)]
pub struct MemoryMap {
    revision: u64,
    count: u64,
    first: Ptr<Ptr<MemoryMapEntry>>,
}
// SAFETY: laid out as in the specification, "Memory Map Feature".
unsafe impl Answer for MemoryMap {
    const ID: [u64; 2] = [0x67cf3d9d378a806f, 0xe304acdfc50c3c62];
}
impl MemoryMap {
    pub fn iter(&self) -> impl ExactSizeIterator<Item = &'static MemoryMapEntry> {
        list(self.count, self.first)
    }
}

#[repr(C)]
pub struct MemoryMapEntry {
    pub base: u64,
    pub len: u64,
    pub kind: u64,
}

#[repr(C)]
pub struct Modules {
    revision: u64,
    count: u64,
    first: Ptr<Ptr<File>>,
}
// SAFETY: laid out as in the specification, "Module Feature"; revision 0 of
// the request has no internal modules.
unsafe impl Answer for Modules {
    const ID: [u64; 2] = [0x3e7e279702be32af, 0xca1c4f3bd1280cee];
}
impl Modules {
    pub fn iter(&self) -> impl ExactSizeIterator<Item = &'static File> {
        list(self.count, self.first)
    }
}

/// A loaded file, up to the last field the kernel reads.
#[repr(C)]
pub struct File {
    revision: u64,
    pub address: u64,
    pub size: u64,
    path: Ptr<c_char>,
    string: Ptr<c_char>,
}
impl File {
    pub fn string(&self) -> &'static CStr {
        text(self.string)
    }
}

#[repr(C)]
pub struct Rsdp {
    revision: u64,
    pub address: u64,
}
// SAFETY: laid out as in the specification, "RSDP Feature".
unsafe impl Answer for Rsdp {
    const ID: [u64; 2] = [0xc5e77b6b397e7b43, 0x27637845accdcf3c];
}

#[repr(C)]
pub struct ExecutableAddress {
    revision: u64,
    pub physical: u64,
    pub virt: u64,
}
// SAFETY: laid out as in the specification, "Executable Address Feature".
unsafe impl Answer for ExecutableAddress {
    const ID: [u64; 2] = [0x71ba76863cc55f63, 0xb2644a48c516a487];
}
