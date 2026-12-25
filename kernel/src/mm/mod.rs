//! Kernel memory management: physical frames now; page tables, the heap
//! and kernel stacks build on this.

pub mod frames;
pub mod heap;
#[cfg(feature = "ktest")]
mod heap_tests;
pub mod image;
pub mod paging;
#[cfg(feature = "ktest")]
mod paging_tests;
#[cfg(feature = "ktest")]
mod tests;

/// Below this physical address nothing goes to the frame allocator: the
/// first MiB holds firmware structures, and the other CPUs start on a page
/// there (crate::cpus) that nothing else may own.
pub const LOW_MEMORY_END: u64 = 1 << 20;
