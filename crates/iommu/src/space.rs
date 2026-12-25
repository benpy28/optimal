//! Which pages of a range of addresses are in use: the addresses a domain
//! gives its buffers, or the memory set aside for devices no unit covers.

use alloc::collections::BTreeMap;

const PAGE: u64 = 4096;

/// Free and taken pages, first fit from the lowest address.
#[derive(Clone, Debug)]
pub struct Space {
    /// Page numbers, first and past the last.
    first: u64,
    end: u64,
    /// First page, and past the last one, of everything taken; no two
    /// overlap.
    taken: BTreeMap<u64, u64>,
}

impl Space {
    /// The whole pages in `first..end`.
    pub fn new(first: u64, end: u64) -> Space {
        Space {
            first: first.div_ceil(PAGE),
            end: end / PAGE,
            taken: BTreeMap::new(),
        }
    }

    /// Never hand out a page with any byte of `first` to `last`. Before
    /// anything is taken; reserved ranges may overlap.
    pub fn reserve(&mut self, first: u64, last: u64) {
        let (mut from, mut to) = (first / PAGE, last / PAGE + 1);
        if last < first {
            return;
        }
        // Join all it touches.
        while let Some((&a, &b)) = self.taken.range(..=to).next_back()
            && b >= from
        {
            self.taken.remove(&a);
            (from, to) = (from.min(a), to.max(b));
        }
        self.taken.insert(from, to);
    }

    /// Take `pages` pages in a row, all below the address `limit`: the
    /// address of the first.
    pub fn take(&mut self, pages: u64, limit: u64) -> Option<u64> {
        if pages == 0 {
            return None;
        }
        let end = self.end.min(limit / PAGE);
        let mut at = self.first;
        for (&a, &b) in &self.taken {
            if a >= at.checked_add(pages)? {
                break;
            }
            at = at.max(b);
        }
        let past = at.checked_add(pages)?;
        if past > end {
            return None;
        }
        self.taken.insert(at, past);
        Some(at * PAGE)
    }

    /// How many pages [`Space::take`] gave from the address `at`.
    pub fn taken(&self, at: u64) -> Option<u64> {
        let end = self.taken.get(&(at / PAGE))?;
        at.is_multiple_of(PAGE).then_some(end - at / PAGE)
    }

    /// Give back what [`Space::take`] returned: how many pages it was.
    /// `None` if nothing was taken from there.
    pub fn give_back(&mut self, at: u64) -> Option<u64> {
        let pages = self.taken(at)?;
        self.taken.remove(&(at / PAGE));
        Some(pages)
    }
}
