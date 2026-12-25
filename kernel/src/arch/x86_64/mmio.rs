//! Device registers in memory.

/// Device registers, mapped uncached for good. Every access is checked to
/// be an aligned one inside them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mmio {
    virt: u64,
    len: u64,
}

impl Mmio {
    /// # Safety
    /// `len` bytes at the kernel address `virt`, which is 8-byte aligned,
    /// stay mapped uncached and readable for good, they are registers and
    /// not memory the kernel uses, and reading one does no more than a
    /// device may do at any time.
    pub unsafe fn new(virt: u64, len: u64) -> Mmio {
        assert!(virt.is_multiple_of(8) && virt.checked_add(len).is_some());
        Mmio { virt, len }
    }

    /// Where they are mapped.
    pub fn address(self) -> u64 {
        self.virt
    }

    /// The `len` bytes at `offset` alone.
    pub fn part(self, offset: u64, len: u64) -> Mmio {
        assert!(offset.is_multiple_of(8) && offset <= self.len && len <= self.len - offset);
        Mmio {
            virt: self.virt + offset,
            len,
        }
    }

    #[inline]
    #[track_caller]
    fn at(self, offset: u64, bytes: u64) -> u64 {
        assert!(offset.is_multiple_of(bytes) && offset < self.len && bytes <= self.len - offset);
        self.virt + offset
    }

    #[inline]
    #[track_caller]
    pub fn read32(self, offset: u64) -> u32 {
        // SAFETY: an aligned register in the mapping (`at`, `new`).
        unsafe { (self.at(offset, 4) as *const u32).read_volatile() }
    }

    #[inline]
    #[track_caller]
    pub fn read64(self, offset: u64) -> u64 {
        // SAFETY: as in read32.
        unsafe { (self.at(offset, 8) as *const u64).read_volatile() }
    }

    /// # Safety
    /// What the device does because of it breaks nothing the kernel relies
    /// on: it writes no memory but what it was given, for one. The same
    /// goes for the other widths.
    #[inline]
    #[track_caller]
    pub unsafe fn write16(self, offset: u64, value: u16) {
        // SAFETY: as in read32, and the caller answers for the effect.
        unsafe { (self.at(offset, 2) as *mut u16).write_volatile(value) }
    }

    /// # Safety
    /// As for write16.
    #[inline]
    #[track_caller]
    pub unsafe fn write32(self, offset: u64, value: u32) {
        // SAFETY: as in write16.
        unsafe { (self.at(offset, 4) as *mut u32).write_volatile(value) }
    }

    /// # Safety
    /// As for write16.
    #[inline]
    #[track_caller]
    pub unsafe fn write64(self, offset: u64, value: u64) {
        // SAFETY: as in write16.
        unsafe { (self.at(offset, 8) as *mut u64).write_volatile(value) }
    }
}

/// Fill `out` from memory something other than the kernel may be writing,
/// a byte at a time.
///
/// # Safety
/// `out.len()` bytes at the kernel address `from` are mapped readable, and
/// are neither registers a read does something to nor memory the kernel
/// writes.
pub unsafe fn read_bytes(from: u64, out: &mut [u8]) {
    for (i, b) in out.iter_mut().enumerate() {
        // SAFETY: the caller's contract.
        *b = unsafe { (from as *const u8).add(i).read_volatile() };
    }
}
