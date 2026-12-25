//! TLB shootdown: after a page is unmapped, or its rights are cut, no CPU may
//! go on using the old translation (Intel SDM Vol. 3A 4.10.5;
//! design/scheduler.md, "TLB: shootdown paths").
//!
//! One CPU at a time asks, holding a lock of the kernel's. It writes down the
//! pages under a new number, interrupts the others, and waits until each has
//! flushed the pages and written that number down as its answer. Only then
//! is the change complete and the memory free for something else.
//!
//! The kernel must let a CPU answer wherever it waits with interrupts off,
//! or two CPUs could wait for each other.

use crate::atomic::{AtomicU64, Ordering};
use crate::const_unless_loom;

/// More pages than this are flushed by flushing everything.
pub const MOST_PAGES: u64 = 64;

/// What is asked of every CPU.
#[derive(Debug)]
pub struct Request {
    number: AtomicU64,
    start: AtomicU64,
    pages: AtomicU64,
}

/// The last request one CPU has answered.
#[derive(Debug)]
pub struct Answered(AtomicU64);

impl Answered {
    const_unless_loom! {
        #[expect(clippy::new_without_default, reason = "used for statics")]
        pub const fn new() -> Answered {
            Answered(AtomicU64::new(0))
        }
    }
}

impl Request {
    const_unless_loom! {
        #[expect(clippy::new_without_default, reason = "used for statics")]
        pub const fn new() -> Request {
            Request {
                number: AtomicU64::new(0),
                start: AtomicU64::new(0),
                pages: AtomicU64::new(0),
            }
        }
    }

    /// Ask for `pages` pages from `start` on to be flushed, after changing the
    /// page tables. Only while every CPU that takes part has answered the
    /// last request and nobody else is asking. Returns the request's number.
    pub fn ask(&self, start: u64, pages: u64) -> u64 {
        self.start.store(start, Ordering::Relaxed);
        self.pages.store(pages, Ordering::Relaxed);
        let number = self.number.load(Ordering::Relaxed) + 1;
        self.number.store(number, Ordering::Release);
        number
    }

    /// Answer the request there is, if this CPU hasn't. `flush` is given the
    /// first address and the number of pages, and must have flushed them when
    /// it returns.
    pub fn answer(&self, mine: &Answered, flush: impl FnOnce(u64, u64)) {
        let number = self.number.load(Ordering::Acquire);
        if mine.0.load(Ordering::Relaxed) == number {
            return;
        }
        flush(
            self.start.load(Ordering::Relaxed),
            self.pages.load(Ordering::Relaxed),
        );
        mine.0.store(number, Ordering::Release);
    }

    /// A CPU begins to take part, or was the one that asked: it owes no answer
    /// to anything so far. While nobody else can ask; a new CPU flushes
    /// everything after this.
    pub fn join(&self, mine: &Answered) {
        mine.0
            .store(self.number.load(Ordering::Relaxed), Ordering::Release);
    }

    /// Has that CPU answered request `number`?
    pub fn answered(&self, theirs: &Answered, number: u64) -> bool {
        theirs.0.load(Ordering::Acquire) >= number
    }
}
