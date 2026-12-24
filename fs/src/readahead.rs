//! Read-around for tree nodes.
//!
//! A cold tree walk that reads one 4 KiB node per request spends nearly all
//! its time waiting for the device. A commit writes the leaves it changed
//! under one parent to consecutive blocks where it can, so when a node has
//! to be read, its siblings usually sit next to it or close by, and
//! reading them in the same request costs little more than reading one.
//!
//! The extra blocks go into this pool **sealed**, exactly as the device
//! returned them. Nothing here is verified or decoded, and nothing here is
//! trusted: a node leaves the pool only through `Store::read_node`, which
//! opens it against the MAC in its parent's pointer like a block fresh from
//! the device, and falls back to the ordinary read (which knows the second
//! copy and records repairs) if that fails. So a wrong, stale or damaged
//! pool entry can cost a read but can never change a result, and a block
//! that is never asked for costs no cryptography.
//!
//! How much to read adapts to whether it helps. A 4 KiB block added to a
//! request costs a few microseconds of transfer, against tens of
//! microseconds or more for a request of its own, so read-around pays even
//! when most of what it reads goes unused. The window doubles while at
//! least 1 in [`GROW`] blocks is used, halves when fewer than 1 in
//! [`SHRINK`] is, and at one block (off) tries again after
//! [`PROBE_MISSES`] misses.

use crate::io::Block;
use crate::ptr::BlockPtr;
use alloc::collections::{BTreeMap, VecDeque};

/// Largest window (128 KiB) and the one a mount starts with, in blocks.
pub const MAX_WINDOW: u64 = 32;
const START_WINDOW: u64 = 8;
/// Outcomes (blocks used, or dropped unused) per window decision.
const TALLY: u32 = 64;
const GROW: u32 = 4;
const SHRINK: u32 = 16;
/// Node misses with the window at one block before it is tried again.
const PROBE_MISSES: u32 = 256;

/// Sealed neighbour blocks, by logical address, and the window.
#[derive(Debug)]
pub struct ReadAhead {
    map: BTreeMap<u64, (u64, BlockPtr, Block)>,
    /// `(sequence number, address)` of the newest `cap` blocks added,
    /// oldest first. Blocks already taken keep their place until it comes
    /// up, so this bounds the pool and cannot grow either.
    order: VecDeque<(u64, u64)>,
    seq: u64,
    cap: usize,
    window: u64,
    used: u32,
    unused: u32,
    misses: u32,
}

impl ReadAhead {
    /// A pool of at most `cap` blocks (0: read-around is off).
    pub fn new(cap: usize) -> Self {
        ReadAhead {
            map: BTreeMap::new(),
            order: VecDeque::new(),
            seq: 0,
            cap,
            window: START_WINDOW,
            used: 0,
            unused: 0,
            misses: 0,
        }
    }

    pub fn contains(&self, p: &BlockPtr) -> bool {
        self.map.get(&p.addr).is_some_and(|(_, q, _)| q == p)
    }

    /// Window for a node that missed, in blocks (1: read it alone).
    pub fn window(&mut self) -> u64 {
        if self.window <= 1 {
            self.misses += 1;
            if self.misses >= PROBE_MISSES {
                self.misses = 0;
                self.window = 2;
            }
        }
        // A window must not push its own blocks out of the pool.
        self.window.min(self.cap as u64 / 2).max(1)
    }

    /// Takes the sealed bytes read for `p`, if they are here.
    pub fn take(&mut self, p: &BlockPtr) -> Option<Block> {
        if !self.contains(p) {
            return None;
        }
        self.tally(true);
        self.map.remove(&p.addr).map(|(_, _, b)| b)
    }

    pub fn put(&mut self, p: BlockPtr, sealed: Block) {
        if self.cap == 0 {
            return;
        }
        self.seq += 1;
        self.map.insert(p.addr, (self.seq, p, sealed));
        self.order.push_back((self.seq, p.addr));
        while self.order.len() > self.cap {
            let Some((seq, a)) = self.order.pop_front() else {
                break;
            };
            if self.map.get(&a).is_some_and(|(s, _, _)| *s == seq) {
                self.map.remove(&a);
                self.tally(false);
            }
        }
    }

    /// A run could not be read. A drive can take seconds to give up on a bad
    /// sector, so nodes near it are read alone until the next probe instead
    /// of paying for a failed run first each time.
    pub fn failed(&mut self) {
        self.window = 1;
        self.misses = 0;
    }

    /// `n` blocks were read only because they lay between wanted ones.
    pub fn gaps(&mut self, n: u64) {
        for _ in 0..n {
            self.tally(false);
        }
    }

    pub fn clear(&mut self) {
        self.map.clear();
        self.order.clear();
    }

    fn tally(&mut self, used: bool) {
        if used {
            self.used += 1;
        } else {
            self.unused += 1;
        }
        if self.used + self.unused < TALLY {
            return;
        }
        if self.used * GROW >= TALLY {
            self.window = (self.window * 2).min(MAX_WINDOW);
        } else if self.used * SHRINK < TALLY {
            self.window = (self.window / 2).max(1);
        }
        (self.used, self.unused) = (0, 0);
    }
}

/// The blocks to read for the node at `at`: `[lo, hi)`, the shortest range
/// inside `at`'s `window`-aligned span that holds `at` and every address in
/// `siblings` that lies in that span.
///
/// The span is aligned so that a scan in either direction, or lookups in
/// any order, read each block once instead of overlapping ranges. Blocks
/// in the range that belong to nobody here (small commits leave a parent's
/// leaves near each other, but not packed) are read and thrown away: that
/// is cheaper than another request.
pub fn range_around(at: u64, window: u64, siblings: impl Iterator<Item = u64>) -> (u64, u64) {
    let base = at - at % window;
    let (mut lo, mut last) = (at, at);
    for a in siblings {
        if a >= base && a - base < window {
            lo = lo.min(a);
            last = last.max(a);
        }
    }
    (lo, last + 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::zero_block;

    fn ptr(addr: u64) -> BlockPtr {
        BlockPtr {
            addr,
            birth: 1,
            ..BlockPtr::NULL
        }
    }

    #[test]
    fn range_covers_the_siblings_in_the_aligned_span() {
        // Window 8 spans: [16, 24), [24, 32), [32, 40).
        let a = [16, 17, 19, 21, 26, 30, 31, 32];
        let r = |at, w| range_around(at, w, a.iter().copied());
        assert_eq!(r(16, 8), (16, 22));
        assert_eq!(r(19, 8), (16, 22));
        assert_eq!(r(21, 8), (16, 22));
        assert_eq!(r(26, 8), (26, 32));
        assert_eq!(r(31, 8), (26, 32));
        // 32 starts a span and is alone in it.
        assert_eq!(r(32, 8), (32, 33));
        // Window 4: [16, 20), [20, 24). Window 1: itself.
        assert_eq!(r(17, 4), (16, 20));
        assert_eq!(r(21, 4), (21, 22));
        assert_eq!(r(17, 1), (17, 18));
        // Siblings in any order, repeated, or none.
        let r = range_around(18, 8, [23, 17, 17].into_iter());
        assert_eq!(r, (17, 24));
        assert_eq!(range_around(18, 8, core::iter::empty()), (18, 19));
    }

    #[test]
    fn pool_is_bounded_and_matches_the_whole_pointer() {
        let mut r = ReadAhead::new(4);
        for a in 0..10 {
            r.put(ptr(a), zero_block());
            assert!(r.map.len() <= 4 && r.order.len() <= 4);
        }
        assert!(!r.contains(&ptr(5)) && r.contains(&ptr(6)));
        // Same address, another birth: not the block that was read.
        let other = BlockPtr { birth: 2, ..ptr(7) };
        assert!(r.take(&other).is_none());
        assert!(r.take(&ptr(7)).is_some());
        assert!(r.take(&ptr(7)).is_none());
        // Reading and using blocks for ever keeps the order list bounded.
        for a in 100..1000 {
            r.put(ptr(a), zero_block());
            assert!(r.take(&ptr(a)).is_some());
            assert!(r.order.len() <= 4);
        }
        // An address added again lives its full time: its older place in
        // the order does not drop it early.
        let mut r = ReadAhead::new(4);
        r.put(ptr(1), zero_block());
        r.put(ptr(2), zero_block());
        r.put(ptr(3), zero_block());
        r.put(ptr(1), zero_block());
        r.put(ptr(4), zero_block());
        assert!(r.contains(&ptr(1)));
        // Off.
        let mut r = ReadAhead::new(0);
        r.put(ptr(1), zero_block());
        assert!(!r.contains(&ptr(1)));
        assert_eq!(r.window(), 1);
    }

    #[test]
    fn window_follows_use() {
        let mut r = ReadAhead::new(1024);
        assert_eq!(r.window(), 8);
        let used = |r: &mut ReadAhead, n: u32, of: u32| {
            for k in 0..of {
                r.tally(k < n);
            }
        };
        // 1 in 4 used: grows to the limit. 1 in 8: stays. 1 in 32: shrinks.
        used(&mut r, 16, 64);
        assert_eq!(r.window(), 16);
        used(&mut r, 16, 64);
        used(&mut r, 16, 64);
        assert_eq!(r.window(), 32);
        used(&mut r, 8, 64);
        assert_eq!(r.window(), 32);
        for w in [16, 8, 4, 2] {
            used(&mut r, 2, 64);
            assert_eq!(r.window(), w);
        }
        // Off after one more, and tried again after PROBE_MISSES misses.
        used(&mut r, 0, 64);
        for _ in 1..PROBE_MISSES {
            assert_eq!(r.window(), 1);
        }
        assert_eq!(r.window(), 2);
        // A small pool caps it.
        assert_eq!(ReadAhead::new(8).window(), 4);
    }
}
