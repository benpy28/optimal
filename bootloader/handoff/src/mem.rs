//! Memory for the handoff: page-table frames and the response arena.

use crate::sys::{self, Use};
use core::ptr;
use optimal_boot_core::paging::FrameSource;

pub const PAGE: u64 = 4096;
pub const BELOW_4G: u64 = 0xffff_f000;

pub fn pages_for(bytes: u64) -> u64 {
    bytes.div_ceil(PAGE)
}

/// Simple bump allocator over a block of pages, for data handed to the kernel.
pub struct Arena {
    pub base: u64,
    pub size: u64,
    pub used: u64,
}

impl Arena {
    pub fn new(base: u64, size: u64) -> Arena {
        Arena {
            base,
            size,
            used: 0,
        }
    }
    pub fn alloc(&mut self, bytes: u64, align: u64) -> Option<u64> {
        let start = (self.base + self.used).checked_add(align - 1)? & !(align - 1);
        let end = start.checked_add(bytes)?;
        if end > self.base + self.size {
            return None;
        }
        self.used = end - self.base;
        // SAFETY: inside the arena's pages, which we own.
        unsafe { core::ptr::write_bytes(start as *mut u8, 0, bytes as usize) };
        Some(start)
    }
}

/// Page-table frames, from up to PT_CHUNKS separately allocated blocks
/// below 4 GiB, so the tables never need one large contiguous hole (on a
/// small, KASLR-fragmented machine there may be none).
pub struct PtArena {
    chunks: [(u64, u64); PT_CHUNKS],
    pub count: usize,
    pub used: u64,
}

const PT_CHUNKS: usize = 64;
/// Frames per chunk: at least 1 MiB, so a typical handoff is one or two
/// blocks (each block is one more memory map entry).
const PT_CHUNK_MIN: u64 = 256;

impl PtArena {
    /// Allocates `frames` frames below 4 GiB in at most PT_CHUNKS blocks.
    pub fn new(frames: u64) -> Option<PtArena> {
        let per = frames.div_ceil(PT_CHUNKS as u64).max(PT_CHUNK_MIN);
        let mut a = PtArena {
            chunks: [(0, 0); PT_CHUNKS],
            count: 0,
            used: 0,
        };
        let mut left = frames;
        while left > 0 {
            let n = left.min(per);
            let Some(base) = sys::alloc(n, Some(BELOW_4G), Use::Data) else {
                a.free();
                return None;
            };
            a.chunks[a.count] = (base, n);
            a.count += 1;
            left -= n;
        }
        Some(a)
    }

    fn free(&mut self) {
        for &(base, n) in &self.chunks[..self.count] {
            sys::free(base, n);
        }
        self.count = 0;
    }
}

impl FrameSource for PtArena {
    fn alloc(&mut self) -> Option<u64> {
        let mut i = self.used;
        let mut p = None;
        for &(base, n) in &self.chunks[..self.count] {
            if i < n {
                p = Some(base + i * PAGE);
                break;
            }
            i -= n;
        }
        let p = p?;
        self.used += 1;
        // SAFETY: inside the arena we allocated.
        unsafe { ptr::write_bytes(p as *mut u8, 0, PAGE as usize) };
        Some(p)
    }
    fn table(&mut self, phys: u64) -> &mut [u64; 512] {
        // SAFETY: only called with frames from this arena (or tables reached
        // through them), which are identity mapped and page aligned.
        unsafe { &mut *(phys as *mut [u64; 512]) }
    }
}
