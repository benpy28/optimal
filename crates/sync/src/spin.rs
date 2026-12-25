//! A spin lock that keeps interrupts off while it is held.

use core::marker::PhantomData;
use core::ops::{Deref, DerefMut};

use crate::atomic::{AtomicBool, Ordering};
use crate::cell::{MutPtr, UnsafeCell};
use crate::{Interrupts, Level, const_unless_loom};

/// Interrupts are off while it is held, so a handler on this CPU never
/// waits for a lock that what it interrupted holds. Unlocking puts them back
/// as they were, so locks nest.
pub struct IrqSpinLock<T, I> {
    locked: AtomicBool,
    level: Level,
    value: UnsafeCell<T>,
    interrupts: PhantomData<fn() -> I>,
}

// SAFETY: the lock gives exclusive access to `value`, so sharing the lock
// between CPUs is sound whenever T can be sent between them.
unsafe impl<T: Send, I> Sync for IrqSpinLock<T, I> {}
// SAFETY: it owns `value` and nothing else that matters.
unsafe impl<T: Send, I> Send for IrqSpinLock<T, I> {}

impl<T, I> IrqSpinLock<T, I> {
    const_unless_loom! {
        pub const fn new(level: Level, value: T) -> Self {
            IrqSpinLock {
                locked: AtomicBool::new(false),
                level,
                value: UnsafeCell::new(value),
                interrupts: PhantomData,
            }
        }
    }
}

impl<T, I: Interrupts> IrqSpinLock<T, I> {
    pub fn lock(&self) -> IrqSpinGuard<'_, T, I> {
        let were_on = I::disable();
        I::taking(self.level);
        while self
            .locked
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            while self.locked.load(Ordering::Relaxed) {
                I::wait();
            }
        }
        IrqSpinGuard {
            value: self.value.get_mut(),
            _held: Held {
                locked: &self.locked,
                level: self.level,
                were_on,
                interrupts: PhantomData,
            },
        }
    }
}

/// The lock, held. It stays on the CPU that took it (it is not `Send`):
/// unlocking restores that CPU's interrupts.
pub struct IrqSpinGuard<'a, T, I: Interrupts> {
    // Dropped in this order: the access ends before the lock opens.
    value: MutPtr<T>,
    _held: Held<'a, I>,
}

struct Held<'a, I: Interrupts> {
    locked: &'a AtomicBool,
    level: Level,
    were_on: bool,
    interrupts: PhantomData<fn() -> I>,
}

impl<I: Interrupts> Drop for Held<'_, I> {
    fn drop(&mut self) {
        self.locked.store(false, Ordering::Release);
        I::released(self.level);
        if self.were_on {
            I::enable();
        }
    }
}

impl<T, I: Interrupts> Deref for IrqSpinGuard<'_, T, I> {
    type Target = T;
    fn deref(&self) -> &T {
        // SAFETY: the lock is held, and the value is only handed out for as
        // long as the guard is borrowed.
        unsafe { self.value.deref() }
    }
}

impl<T, I: Interrupts> DerefMut for IrqSpinGuard<'_, T, I> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: the lock is held, and the guard is borrowed exclusively.
        unsafe { self.value.deref() }
    }
}
