//! Stack traces by walking frame pointers (the kernel is built with
//! `-C force-frame-pointers=yes`, so every function saves RBP).

use crate::println;

const MAX_FRAMES: usize = 32;

fn plausible_stack(addr: u64) -> bool {
    // Higher-half addresses only (kernel stacks live in the HHDM or the image).
    addr >= 0xffff_8000_0000_0000 && addr.is_multiple_of(8)
}

pub fn print_from(rip: u64, mut rbp: u64) {
    println!("backtrace:");
    if crate::mm::image::is_code(rip) {
        let offset = rip - crate::mm::image::start();
        println!("  #0  {rip:#018x}  image + {offset:#x}");
    } else {
        println!("  #0  {rip:#018x}");
    }
    for i in 1..MAX_FRAMES {
        if !plausible_stack(rbp) {
            break;
        }
        // SAFETY: rbp points at a saved [previous rbp, return address] pair
        // pushed by a function prologue; the address was range-checked above.
        let [next, ret] = unsafe { (rbp as *const [u64; 2]).read_volatile() };
        if ret == 0 || !crate::mm::image::is_code(ret) {
            break;
        }
        let offset = ret - crate::mm::image::start();
        println!("  #{i:<2} {ret:#018x}  image + {offset:#x}");
        if next <= rbp {
            break; // stacks grow down, so callers' frames are at higher addresses
        }
        rbp = next;
    }
}

/// Print a trace of the current call stack (used by the panic handler).
pub fn print_here() {
    let rbp: u64;
    // SAFETY: reading RBP has no side effects.
    unsafe {
        core::arch::asm!("mov {}, rbp", out(reg) rbp, options(nomem, nostack, preserves_flags))
    };
    print_from(print_here as *const () as u64, rbp);
}
