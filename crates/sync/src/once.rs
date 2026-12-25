//! A value set once and then only read.

use core::mem::MaybeUninit;

use crate::atomic::{AtomicU8, Ordering};
use crate::cell::UnsafeCell;
use crate::const_unless_loom;

const UNINIT: u8 = 0;
const RUNNING: u8 = 1;
const DONE: u8 = 2;

/// A value set exactly once, then read-only forever. It is never dropped.
pub struct Once<T> {
    state: AtomicU8,
    value: UnsafeCell<MaybeUninit<T>>,
}

// SAFETY: after `set` the value is never mutated again, so shared reads from
// any CPU are sound when T is Sync; `set` hands T over, so T must be Send.
unsafe impl<T: Send + Sync> Sync for Once<T> {}
// SAFETY: it owns the value and nothing else that matters.
unsafe impl<T: Send> Send for Once<T> {}

impl<T> Once<T> {
    const_unless_loom! {
        #[expect(clippy::new_without_default, reason = "used for statics")]
        pub const fn new() -> Self {
            Once {
                state: AtomicU8::new(UNINIT),
                value: UnsafeCell::new(MaybeUninit::uninit()),
            }
        }
    }

    /// Store the value. Panics if it was already set (or is being set).
    #[allow(clippy::unwrap_used, reason = "just set")]
    pub fn set(&self, value: T) -> &T {
        assert!(
            self.state
                .compare_exchange(UNINIT, RUNNING, Ordering::Acquire, Ordering::Relaxed)
                .is_ok(),
            "Once::set called twice"
        );
        {
            let cell = self.value.get_mut();
            // SAFETY: only one call ever gets past the exchange, and nobody
            // reads before DONE.
            unsafe { cell.deref() }.write(value);
        }
        self.state.store(DONE, Ordering::Release);
        self.get().unwrap()
    }

    pub fn get(&self) -> Option<&T> {
        if self.state.load(Ordering::Acquire) != DONE {
            return None;
        }
        // SAFETY: DONE means the value was written, and it is never written
        // again.
        Some(self.value.with(|p| unsafe { &*p.cast::<T>() }))
    }
}
