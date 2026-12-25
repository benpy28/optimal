//! A sequence lock: a few numbers that change together, rarely, and are
//! read often and without waiting for a lock.

use crate::atomic::{AtomicU64, Ordering, fence};
use crate::spin::{IrqSpinGuard, IrqSpinLock};
use crate::{Interrupts, Level};

/// `N` words behind a count that is odd while they change. A reader that saw
/// it odd, or changed, reads again. The words are atomics, so an overlapping
/// read is a stale value to throw away, never undefined behaviour.
///
/// Changing them takes a lock that keeps interrupts off, so a handler never
/// waits for a change it interrupted.
pub struct Seq<const N: usize, I> {
    count: AtomicU64,
    words: Words<N>,
    writer: IrqSpinLock<(), I>,
}

/// The words, one load each: they belong together only as far as
/// [`Seq::read`] or [`Writer`] says.
pub struct Words<const N: usize>([AtomicU64; N]);

impl<const N: usize> Words<N> {
    #[inline(always)]
    #[allow(clippy::indexing_slicing, reason = "callers know how many there are")]
    pub fn get(&self, i: usize) -> u64 {
        self.0[i].load(Ordering::Relaxed)
    }
}

impl<const N: usize, I: Interrupts> Seq<N, I> {
    /// `level` is that of the lock for changing them.
    pub fn new(level: Level, words: [u64; N]) -> Self {
        Seq {
            count: AtomicU64::new(0),
            words: Words(words.map(AtomicU64::new)),
            writer: IrqSpinLock::new(level, ()),
        }
    }

    /// What `f` makes of the words, from a run of it during which they did
    /// not change. `f` may run more than once.
    #[inline]
    pub fn read<R>(&self, f: impl Fn(&Words<N>) -> R) -> R {
        loop {
            let before = self.count.load(Ordering::Acquire);
            if before & 1 == 0 {
                let r = f(&self.words);
                // Orders the loads of the words before the second load of
                // the count.
                fence(Ordering::Acquire);
                if self.count.load(Ordering::Relaxed) == before {
                    return r;
                }
            }
            I::wait();
        }
    }

    /// The right to change them.
    pub fn writer(&self) -> Writer<'_, N, I> {
        Writer {
            seq: self,
            _lock: self.writer.lock(),
        }
    }
}

/// Nobody else changes the words while this exists.
pub struct Writer<'a, const N: usize, I: Interrupts> {
    seq: &'a Seq<N, I>,
    _lock: IrqSpinGuard<'a, (), I>,
}

impl<const N: usize, I: Interrupts> Writer<'_, N, I> {
    pub fn words(&self) -> &Words<N> {
        &self.seq.words
    }

    /// Change them to what `f` returns, or not at all for `None`. `f` runs
    /// when every reader still reading will read again: whatever such a
    /// reader does after `f` has begun is not used.
    ///
    /// `f` must not read this [`Seq`], which would wait for itself. It can
    /// use [`Writer::words`].
    pub fn change(&mut self, f: impl FnOnce() -> Option<[u64; N]>) -> bool {
        let count = self.seq.count.fetch_add(1, Ordering::Relaxed);
        // Nothing below becomes visible, and nothing in `f` is read, before
        // the odd count can be seen.
        fence(Ordering::SeqCst);
        let new = f();
        if let Some(new) = new {
            for (word, value) in self.seq.words.0.iter().zip(new) {
                word.store(value, Ordering::Relaxed);
            }
        }
        self.seq.count.store(count + 2, Ordering::Release);
        new.is_some()
    }
}
