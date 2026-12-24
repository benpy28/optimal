//! Copy-on-write never overwrites a live block: a model of the quarantine
//! protocol, with an invariant Kani proves inductive (so it holds for runs
//! of any length), and seeded runs as a cross-check.
//!
//! **The property.** A *write* only ever goes to a block the allocator
//! just handed out. So it is enough to show that the allocator never hands
//! out a block that a *protected* commit references. Protected commits are
//! the newest durable commit and the K = [`QUARANTINE_COMMITS`] commits
//! before it: the ones the lying-drive promise lets mount land on
//! (DESIGN.md, "Crash consistency"). Commits are counted along the chain
//! the volume really went through, across mounts and fallbacks, whatever
//! their generation numbers.
//!
//! **What is real code and what is model.** The release rule is the real
//! [`releases`] (the only rule [`Space::committed`](crate::space::Space::committed)
//! and the space planner use). The allocator is its proved contract (K2,
//! `find_run`): it hands out only blocks that are free in the bitmap and
//! not quarantined. Freeing, committing, failed attempts and mounting
//! mirror `Space::free`, `Space::committed`, `Filesystem::commit`'s
//! numbering and `Body::back`, with sets as bit masks over [`BLOCKS`]
//! blocks instead of `RangeSet`s (Kani can't explore the `BTreeMap`
//! inside one). Every rule acts on each block on its own; the block count
//! only bounds how many batches can be held at once. That the real code
//! behaves as modelled is not proved; `tests/cow_guard.rs` tests it: every
//! device write is checked against the blocks fsck finds in every
//! protected commit.
//!
//! **The proof** is by induction. [`Model::invariant`] holds on a freshly
//! formatted volume, and from *any* state that meets it every step keeps
//! it: allocating (which never takes a protected block), freeing,
//! recording a commit (any clock reading), releasing a batch the real
//! rule lets go, a commit attempt that fails after using up a generation
//! number, and mounting. A mount restores the state right after a
//! protected commit was recorded (the free log it reads was written before
//! that commit released anything), which met the invariant then.

use crate::space::{QUARANTINE_COMMITS, releases};

/// Blocks in the model (bits of a `u8` mask).
const BLOCKS: u32 = 4;
/// Held batches are disjoint and non-empty, so at most one per block.
const BATCHES: usize = BLOCKS as usize;
/// Protected commits: the newest and K before it.
const KEEP: usize = QUARANTINE_COMMITS as usize + 1;

/// One durable commit.
#[derive(Clone, Copy, Default, Debug)]
struct Commit {
    generation: u64,
    /// Blocks it references (the bitmap committed with it).
    refs: u8,
}

/// Blocks freed by one commit (`FreedBatch`).
#[derive(Clone, Copy, Default, Debug)]
struct Batch {
    generation: u64,
    time_ns: i64,
    set: u8,
}

/// The volume's state, plus the protected commits as ghost state. Loops
/// run over whole arrays with a guard rather than over symbolic slices,
/// which keeps Kani's formulas small.
#[derive(Clone, Debug)]
struct Model {
    /// Blocks the open transaction references (the in-memory bitmap).
    used: u8,
    /// Blocks handed out in the open transaction (`alloc_now`).
    alloc_now: u8,
    /// Blocks freed in the open transaction (`freed_now`).
    freed_now: u8,
    /// Quarantine: `batches[..held_len]`, oldest first.
    batches: [Batch; BATCHES],
    held_len: usize,
    /// Protected commits, oldest first: `kept[..kept_len]`.
    kept: [Commit; KEEP],
    kept_len: usize,
    /// How many of them (the newest ones) the volume has on record: itself
    /// and its history. A mount may know fewer than there are.
    known: usize,
    /// Newest generation number used so far, by a commit, a lost commit
    /// or a failed attempt (`gen_floor`).
    floor: u64,
    min_ns: i64,
}

impl Model {
    /// A freshly formatted volume: nothing referenced, generation 0.
    fn new(min_ns: i64) -> Self {
        Model {
            used: 0,
            alloc_now: 0,
            freed_now: 0,
            batches: [Batch::default(); BATCHES],
            held_len: 0,
            kept: [Commit::default(); KEEP],
            kept_len: 1,
            known: 1,
            floor: 0,
            min_ns,
        }
    }

    /// Blocks of held batches freed by a commit newer than `after`
    /// (`None`: all held batches).
    fn held(&self, after: Option<u64>) -> u8 {
        let mut m = 0;
        for (i, b) in self.batches.iter().enumerate() {
            if i < self.held_len && after.is_none_or(|g| b.generation > g) {
                m |= b.set;
            }
        }
        m
    }

    fn protected(&self) -> u8 {
        let mut m = 0;
        for (i, c) in self.kept.iter().enumerate() {
            if i < self.kept_len {
                m |= c.refs;
            }
        }
        m
    }

    fn newest(&self) -> Commit {
        let mut n = self.kept[0];
        for (i, c) in self.kept.iter().enumerate() {
            if i + 1 == self.kept_len {
                n = *c;
            }
        }
        n
    }

    /// The inductive invariant. With it, the allocator (which takes only
    /// blocks outside `used`, `freed_now` and the quarantine) can't hand
    /// out a protected block.
    ///
    /// 0. The open transaction's sets and the held batches are disjoint.
    /// 1. Blocks handed out in the open transaction are referenced and
    ///    belong to no protected commit.
    /// 2. Shape: 1 to K + 1 protected commits, at least one on record, at
    ///    most one held batch per block.
    /// 3. No commit is numbered above `floor`.
    /// 4. Held batches are non-empty, disjoint, and not newer than the
    ///    newest commit.
    /// 5. Generations grow along the chain (by any amount).
    /// 6. Coverage: every block a protected commit `c` references is still
    ///    referenced, freed in the open transaction, or in a held batch
    ///    freed by a commit after `c`.
    fn invariant(&self) -> bool {
        self.violations() == 0
    }

    /// Which parts of [`invariant`](Self::invariant) fail, one bit each.
    fn violations(&self) -> u32 {
        let (held, protected) = (self.held(None), self.protected());
        let newest = self.newest().generation;
        let mut v = 0;
        let mut fail = |part: u32, ok: bool| {
            if !ok {
                v |= 1 << part;
            }
        };
        fail(
            0,
            self.used & self.freed_now == 0 && (self.used | self.freed_now) & held == 0,
        );
        fail(
            1,
            self.alloc_now & !self.used == 0 && self.alloc_now & protected == 0,
        );
        fail(
            2,
            (1..=KEEP).contains(&self.kept_len)
                && (1..=self.kept_len).contains(&self.known)
                && self.held_len <= BATCHES,
        );
        fail(3, newest <= self.floor);
        let mut seen = 0u8;
        for (i, b) in self.batches.iter().enumerate() {
            if i < self.held_len {
                fail(4, b.set != 0 && b.set & seen == 0 && b.generation <= newest);
                seen |= b.set;
            }
        }
        for i in 1..KEEP {
            if i < self.kept_len {
                fail(5, self.kept[i - 1].generation < self.kept[i].generation);
            }
        }
        for (i, c) in self.kept.iter().enumerate() {
            if i < self.kept_len {
                let covered = self.used | self.freed_now | self.held(Some(c.generation));
                fail(6, c.refs & !covered == 0);
            }
        }
        v
    }

    /// The allocator hands out `bit` if it is free and not quarantined
    /// (`find_run`'s proved contract), and the caller then writes it.
    /// Returns whether it did.
    fn alloc(&mut self, bit: u8) -> bool {
        if (self.used | self.freed_now | self.held(None)) & bit != 0 {
            return false;
        }
        assert!(
            self.protected() & bit == 0,
            "a write would overwrite a block a protected commit references"
        );
        self.used |= bit;
        self.alloc_now |= bit;
        true
    }

    /// `Space::free`: a block this transaction allocated is free at once;
    /// any other is quarantined.
    fn free(&mut self, bit: u8) {
        if self.used & bit == 0 {
            return;
        }
        self.used &= !bit;
        if self.alloc_now & bit != 0 {
            self.alloc_now &= !bit;
        } else {
            self.freed_now |= bit;
        }
    }

    /// The first half of a commit: the new commit is durable. Its frees
    /// join the quarantine, batch times are clamped to the clock (which may
    /// have gone backwards), and it becomes the newest protected commit.
    fn record(&mut self, now_ns: i64) {
        let generation = self.floor + 1;
        if self.freed_now != 0 {
            // Held batches are disjoint and non-empty, and `freed_now` is
            // disjoint from them: there is room.
            assert!(self.held_len < BATCHES);
            for (i, b) in self.batches.iter_mut().enumerate() {
                if i == self.held_len {
                    *b = Batch {
                        generation,
                        time_ns: now_ns,
                        set: self.freed_now,
                    };
                }
            }
            self.held_len += 1;
        }
        for b in self.batches.iter_mut() {
            b.time_ns = b.time_ns.min(now_ns);
        }
        self.floor = generation;
        self.freed_now = 0;
        self.alloc_now = 0;
        if self.kept_len == KEEP {
            for i in 1..KEEP {
                self.kept[i - 1] = self.kept[i];
            }
        } else {
            self.kept_len += 1;
        }
        for (i, k) in self.kept.iter_mut().enumerate() {
            if i + 1 == self.kept_len {
                *k = Commit {
                    generation,
                    refs: self.used,
                };
            }
        }
        self.known = (self.known + 1).min(KEEP);
    }

    /// Whether the oldest held batch leaves the quarantine at the newest
    /// commit, by the real rule.
    fn may_release(&self, now_ns: i64) -> bool {
        let h = self.batches[0];
        // `Body::back(K)`: 0 while fewer commits are on record.
        let kth_back = if self.known == KEEP {
            self.kept[0].generation
        } else {
            0
        };
        self.held_len > 0 && releases(kth_back, h.generation, now_ns, h.time_ns, self.min_ns)
    }

    /// The second half of a commit, repeated while the rule allows: the
    /// oldest held batch leaves the quarantine. Returns its blocks.
    fn release_oldest(&mut self) -> u8 {
        let set = self.batches[0].set;
        for i in 1..BATCHES {
            self.batches[i - 1] = self.batches[i];
        }
        self.batches[BATCHES - 1] = Batch::default();
        self.held_len -= 1;
        set
    }

    /// A commit attempt failed after a superblock write may have started:
    /// its number is used up (`gen_floor`), the transaction stays open.
    fn fail_attempt(&mut self) {
        self.floor += 1;
    }

    /// A mount on this state, taken right after its newest commit was
    /// recorded: numbers up to `floor` were used since, and the superblock
    /// or history entry it was found in lists `known` commits.
    fn mount(&mut self, floor: u64, known: usize) {
        self.floor = self.floor.max(floor);
        self.known = self.known.min(known);
    }
}

#[cfg(kani)]
mod proofs {
    use super::*;

    /// Any state that meets the invariant, over [`BLOCKS`] blocks.
    fn any_state() -> Model {
        let mut m = Model::new(kani::any());
        let mask = (1u8 << BLOCKS) - 1;
        m.used = kani::any::<u8>() & mask;
        m.alloc_now = kani::any::<u8>() & mask;
        m.freed_now = kani::any::<u8>() & mask;
        m.held_len = kani::any();
        for b in m.batches.iter_mut() {
            *b = Batch {
                generation: kani::any(),
                time_ns: kani::any(),
                set: kani::any::<u8>() & mask,
            };
        }
        m.kept_len = kani::any();
        m.known = kani::any();
        for c in m.kept.iter_mut() {
            c.generation = kani::any();
            c.refs = kani::any::<u8>() & mask;
        }
        m.floor = kani::any();
        kani::assume(m.floor < u64::MAX);
        kani::assume(m.invariant());
        m
    }

    fn block() -> u8 {
        let b: u32 = kani::any();
        kani::assume(b < BLOCKS);
        1 << b
    }

    fn assert_invariant(m: &Model) {
        let v = m.violations();
        assert!(v & 1 == 0, "0: transaction sets and quarantine disjoint");
        assert!(v & 2 == 0, "1: alloc_now referenced and unprotected");
        assert!(v & 4 == 0, "2: shape");
        assert!(v & 8 == 0, "3: floor");
        assert!(v & 16 == 0, "4: batches non-empty, disjoint, not newer");
        assert!(v & 32 == 0, "5: generations grow");
        assert!(v & 64 == 0, "6: coverage");
    }

    /// Base case: a freshly formatted volume meets the invariant.
    #[kani::proof]
    #[kani::unwind(10)]
    fn a_fresh_volume_meets_the_invariant() {
        assert_invariant(&Model::new(kani::any()));
    }

    /// Allocating keeps the invariant and never hands out a block a
    /// protected commit references (asserted in `alloc`).
    #[kani::proof]
    #[kani::unwind(10)]
    fn allocating_keeps_the_invariant() {
        let mut m = any_state();
        let got = m.alloc(block());
        kani::cover!(got, "a block is handed out");
        assert_invariant(&m);
    }

    #[kani::proof]
    #[kani::unwind(10)]
    fn freeing_keeps_the_invariant() {
        let mut m = any_state();
        m.free(block());
        assert_invariant(&m);
    }

    /// The first half of a commit, at any clock reading.
    #[kani::proof]
    #[kani::unwind(10)]
    fn recording_a_commit_keeps_the_invariant() {
        let mut m = any_state();
        m.record(kani::any());
        assert_invariant(&m);
    }

    /// The second half: the oldest held batch leaves the quarantine
    /// because the real rule says so (any clock reading, any minimum
    /// time). It covers every batch a commit releases, one at a time.
    #[kani::proof]
    #[kani::unwind(10)]
    fn releasing_a_batch_keeps_the_invariant() {
        let mut m = any_state();
        let allowed = m.may_release(kani::any());
        kani::cover!(allowed, "a batch is released");
        if allowed {
            m.release_oldest();
            assert_invariant(&m);
        }
    }

    #[kani::proof]
    #[kani::unwind(10)]
    fn a_failed_attempt_keeps_the_invariant() {
        let mut m = any_state();
        m.fail_attempt();
        assert_invariant(&m);
    }

    /// Mounting, with any numbers used since and any part of the chain on
    /// record.
    #[kani::proof]
    #[kani::unwind(10)]
    fn mounting_keeps_the_invariant() {
        let mut m = any_state();
        kani::assume(m.alloc_now == 0 && m.freed_now == 0 && m.used == m.newest().refs);
        let known: usize = kani::any();
        kani::assume(known >= 1);
        m.mount(kani::any(), known);
        assert_invariant(&m);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sim::Rng;

    #[derive(Default)]
    struct Tally {
        writes: u64,
        /// Writes to a block that had left the quarantine before.
        reused: u64,
        /// Mounts that landed below the newest commit.
        fallbacks: u64,
        failed: u64,
    }

    /// One seeded run of `steps` operations: allocate, free, commit (clock
    /// mostly forward), failed attempts, and power cuts with a mount on
    /// any protected commit. Checks the invariant after every step.
    fn run(seed: u64, steps: usize, t: &mut Tally) {
        let mut r = Rng::new(seed);
        let mut m = Model::new([0, 0, 5, 40][r.below(4) as usize]);
        // The state as each protected commit was recorded, oldest first.
        let mut after = std::vec![m.clone()];
        let (mut released, mut clock) = (0u8, 0i64);
        for _ in 0..steps {
            let bit = 1 << r.below(BLOCKS as u64);
            match r.below(32) {
                0..=9 => {
                    if m.alloc(bit) {
                        t.writes += 1;
                        t.reused += (released & bit != 0) as u64;
                    }
                }
                10..=16 => m.free(bit),
                17..=29 => {
                    clock += r.below(24) as i64 - 4;
                    m.record(clock);
                    after.push(m.clone());
                    if after.len() > KEEP {
                        after.remove(0);
                    }
                    while m.may_release(clock) {
                        released |= m.release_oldest();
                    }
                }
                30 => {
                    m.fail_attempt();
                    t.failed += 1;
                }
                _ => {
                    let i = r.below(after.len() as u64) as usize;
                    t.fallbacks += (i + 1 < after.len()) as u64;
                    let floor = m.floor;
                    m = after[i].clone();
                    m.mount(floor, 1 + r.below(KEEP as u64) as usize);
                    after.truncate(i + 1);
                }
            }
            assert!(m.invariant(), "seed {seed}: {:#b} {m:?}", m.violations());
        }
    }

    /// Set OFS_SEED to replay one.
    #[test]
    fn seeded_runs_never_overwrite_a_protected_block() {
        let base = std::env::var("OFS_SEED")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(0xc0ffee_u64);
        let mut t = Tally::default();
        for i in 0..2000u64 {
            run(base ^ i.wrapping_mul(0x9e37_79b9_7f4a_7c15), 400, &mut t);
        }
        std::eprintln!(
            "{} writes, {} to a released block, {} fallbacks, {} failed attempts",
            t.writes,
            t.reused,
            t.fallbacks,
            t.failed
        );
        assert!(t.reused > 1000 && t.fallbacks > 1000 && t.failed > 1000);
    }
}
