//! Copy-on-write never overwrites a live block: a model of the quarantine
//! protocol, with an invariant Kani proves inductive (so it holds for runs
//! of any length), and seeded runs as a cross-check.
//!
//! **The property.** A *write* only ever goes to a block the allocator
//! just handed out. So it is enough to show that the allocator never hands
//! out a block that a *protected* commit references. Protected commits are
//! the ones mount may have to land on (DESIGN.md, "Crash consistency"):
//! the newest durable commit and the commits before it, back to whichever
//! comes later of the commit the volume was last mounted at and the commit
//! K = [`QUARANTINE_COMMITS`] back from the newest. That is the lying-drive
//! promise: if a drive lost at most K commits, mount lands on the last
//! commit before the drop point, and a mounted commit was read back after a
//! power cycle, so it is on the media and nothing before it is needed.
//!
//! **What is real code and what is model.** The release rule is the real
//! [`releases`] (the only rule [`Space::committed`](crate::space::Space::committed)
//! and the space planner use). The allocator is its proved contract (K2,
//! `find_run`): it hands out only blocks that are free in the bitmap and
//! not quarantined. Freeing, committing and mounting mirror `Space::free`,
//! `Space::committed`, `Filesystem::commit`'s numbering
//! (`txn_generation`) and mount's fallback (`gen_floor`), with sets as
//! bit masks over [`BLOCKS`] blocks instead of `RangeSet`s (Kani can't
//! explore the `BTreeMap` inside one). Every rule acts on each block on its
//! own; the block count only bounds how many batches can be held at once.
//! The glue between those and the device is checked on the real code by
//! the live-block guard in the seeded tests (`tests/cow_guard.rs`): every
//! device write is checked against the blocks fsck finds in every
//! protected commit.
//!
//! **The proof** is by induction. [`Model::invariant`] holds on a freshly
//! formatted volume; from *any* state that meets it (any sets, any
//! generation numbers, any number of protected commits up to K + 1, any
//! minimum quarantine time) every step keeps it: allocating (which never
//! takes a protected block), freeing, recording a commit (any clock
//! reading, which may go backwards), releasing a batch the real rule lets
//! go, and mounting. A mount restores the state the volume was in right
//! after a protected commit, which met the invariant then; the mount
//! harness proves that cutting it down to that commit, with newer
//! generations written since, still meets it.
//!
//! A mount restores the quarantine as it stood after its commit released
//! batches, which holds no more than the free log the real mount reads
//! (that log is written before the release), so the model never protects
//! more than the code does.

use crate::space::{QUARANTINE_COMMITS, releases};

/// Blocks in the model (bits of a `u8` mask).
pub(crate) const BLOCKS: u32 = 4;
/// Held batches are disjoint and non-empty, so at most one per block.
const BATCHES: usize = BLOCKS as usize;
/// Commits kept as possible mount targets: the newest and K before it.
const KEEP: usize = QUARANTINE_COMMITS as usize + 1;

/// One durable commit a mount may land on.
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
pub(crate) struct Model {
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
    /// Generation of the commit the volume is at (`body.generation`).
    generation: u64,
    /// Newest generation ever written (`gen_floor` after a fallback).
    floor: u64,
    min_ns: i64,
}

impl Model {
    /// A freshly formatted volume: nothing referenced, generation 0.
    pub(crate) fn new(min_ns: i64) -> Self {
        Model {
            used: 0,
            alloc_now: 0,
            freed_now: 0,
            batches: [Batch::default(); BATCHES],
            held_len: 0,
            kept: [Commit::default(); KEEP],
            kept_len: 1,
            generation: 0,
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
    /// 2. Shape: 1 to K + 1 protected commits, at most one held batch per
    ///    block, and the volume is at the newest commit.
    /// 3. Only a mounted volume (one protected commit) can have written a
    ///    newer generation than the one it is at.
    /// 4. Held batches are non-empty, disjoint, and not newer than the
    ///    volume.
    /// 5. No held batch was freed between the oldest protected commit and
    ///    the next (no commit was made there).
    /// 6. Protected commits: each is one generation after the one before,
    ///    except the first commit after a mount, which may jump
    ///    (`gen_floor`).
    /// 7. Coverage: every block a protected commit `c` references is still
    ///    referenced, freed in the open transaction, or in a held batch
    ///    freed by a commit after `c`.
    pub(crate) fn invariant(&self) -> bool {
        self.violations() == 0
    }

    /// Which parts of [`invariant`](Self::invariant) fail, one bit each.
    fn violations(&self) -> u32 {
        let (held, protected) = (self.held(None), self.protected());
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
                && self.held_len <= BATCHES
                && self.generation == self.newest().generation,
        );
        fail(
            3,
            self.floor >= self.generation && (self.kept_len == 1 || self.floor == self.generation),
        );
        let (first, second) = (self.kept[0].generation, self.kept[1].generation);
        let mut seen = 0u8;
        for (i, b) in self.batches.iter().enumerate() {
            if i < self.held_len {
                fail(
                    4,
                    b.set != 0 && b.set & seen == 0 && b.generation <= self.generation,
                );
                fail(
                    5,
                    self.kept_len < 2 || b.generation <= first || b.generation >= second,
                );
                seen |= b.set;
            }
        }
        for i in 1..KEEP {
            if i < self.kept_len {
                let (a, b) = (self.kept[i - 1].generation, self.kept[i].generation);
                fail(
                    6,
                    if i == 1 {
                        a < b
                    } else {
                        a.checked_add(1) == Some(b)
                    },
                );
            }
        }
        for (i, c) in self.kept.iter().enumerate() {
            if i < self.kept_len {
                let covered = self.used | self.freed_now | self.held(Some(c.generation));
                fail(7, c.refs & !covered == 0);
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

    /// A commit at clock `now_ns`: `Filesystem::commit`, then
    /// `Space::committed`. Returns the blocks it released.
    fn commit(&mut self, now_ns: i64) -> u8 {
        self.record(now_ns);
        let mut released = 0;
        for _ in 0..BATCHES {
            if self.held_len > 0 && self.may_release(now_ns) {
                released |= self.release_oldest();
            }
        }
        released
    }

    /// The first half of a commit: the new commit is durable. Its frees
    /// join the quarantine, batch times are clamped to the clock (which may
    /// have gone backwards), and it becomes the newest protected commit.
    /// (`Space::committed` releases before the new commit is recorded
    /// anywhere; releasing reads only the new generation, so the order of
    /// the two halves changes nothing.)
    fn record(&mut self, now_ns: i64) {
        let generation = self.generation.max(self.floor) + 1;
        if self.freed_now != 0 {
            // Held batches are disjoint and non-empty, and so is
            // `freed_now` from them: there is room.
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
            if b.time_ns > now_ns {
                b.time_ns = now_ns;
            }
        }
        self.generation = generation;
        self.floor = self.floor.max(generation);
        self.freed_now = 0;
        self.alloc_now = 0;
        let c = Commit {
            generation,
            refs: self.used,
        };
        if self.kept_len == KEEP {
            for i in 1..KEEP {
                self.kept[i - 1] = self.kept[i];
            }
            self.kept[KEEP - 1] = c;
        } else {
            for (i, k) in self.kept.iter_mut().enumerate() {
                if i == self.kept_len {
                    *k = c;
                }
            }
            self.kept_len += 1;
        }
    }

    /// Whether the oldest held batch leaves the quarantine at the newest
    /// commit, by the real rule.
    fn may_release(&self, now_ns: i64) -> bool {
        let h = self.batches[0];
        releases(
            self.generation,
            h.generation,
            now_ns,
            h.time_ns,
            self.min_ns,
        )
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

    /// A mount on this state, taken right after its newest commit: power
    /// was cut, everything newer (up to generation `floor`) is lost, and
    /// new commits are numbered above `floor` (`gen_floor`). The mounted
    /// commit was read back from the media, so it is the oldest one
    /// protected from now on.
    fn mount(&mut self, floor: u64) {
        let c = self.newest();
        self.kept[0] = c;
        self.kept_len = 1;
        self.floor = self.floor.max(floor);
    }
}

#[cfg(kani)]
mod proofs {
    use super::*;

    /// Any state at all, over [`BLOCKS`] blocks: each harness then keeps
    /// only those meeting the invariant.
    fn any_state() -> Model {
        let min_ns: i64 = kani::any();
        kani::assume(min_ns >= 0);
        let mut m = Model::new(min_ns);
        let mask = (1u8 << BLOCKS) - 1;
        m.used = kani::any::<u8>() & mask;
        m.alloc_now = kani::any::<u8>() & mask;
        m.freed_now = kani::any::<u8>() & mask;
        m.held_len = kani::any();
        kani::assume(m.held_len <= BATCHES);
        for b in m.batches.iter_mut() {
            *b = Batch {
                generation: kani::any(),
                time_ns: kani::any(),
                set: kani::any::<u8>() & mask,
            };
        }
        m.kept_len = kani::any();
        kani::assume((1..=KEEP).contains(&m.kept_len));
        for c in m.kept.iter_mut() {
            c.generation = kani::any();
            c.refs = kani::any::<u8>() & mask;
        }
        m.generation = m.newest().generation;
        m.floor = kani::any();
        kani::assume(m.floor < u64::MAX);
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
        assert!(
            v & 32 == 0,
            "5: no batch between the first two protected commits"
        );
        assert!(v & 64 == 0, "6: protected generations");
        assert!(v & 128 == 0, "7: coverage");
    }

    /// Base case: a freshly formatted volume meets the invariant.
    #[kani::proof]
    #[kani::unwind(10)]
    fn a_fresh_volume_meets_the_invariant() {
        let min_ns: i64 = kani::any();
        kani::assume(min_ns >= 0);
        assert_invariant(&Model::new(min_ns));
    }

    /// Allocating keeps the invariant and never hands out a block a
    /// protected commit references (asserted in `alloc`).
    #[kani::proof]
    #[kani::unwind(10)]
    fn allocating_keeps_the_invariant() {
        let mut m = any_state();
        kani::assume(m.invariant());
        m.alloc(block());
        assert_invariant(&m);
    }

    #[kani::proof]
    #[kani::unwind(10)]
    fn freeing_keeps_the_invariant() {
        let mut m = any_state();
        kani::assume(m.invariant());
        m.free(block());
        assert_invariant(&m);
    }

    /// The first half of a commit, at any clock reading.
    #[kani::proof]
    #[kani::unwind(10)]
    fn recording_a_commit_keeps_the_invariant() {
        let mut m = any_state();
        kani::assume(m.invariant());
        m.record(kani::any());
        assert_invariant(&m);
    }

    /// The second half: the oldest held batch leaves the quarantine
    /// because the real rule says so at the newest commit (any clock
    /// reading, any minimum time). Releasing reads only the newest
    /// generation, so this covers every batch `commit` releases.
    #[kani::proof]
    #[kani::unwind(10)]
    fn releasing_a_batch_keeps_the_invariant() {
        let mut m = any_state();
        kani::assume(m.invariant());
        kani::assume(m.held_len > 0 && m.may_release(kani::any()));
        m.release_oldest();
        assert_invariant(&m);
    }

    /// Mounting on a state taken right after its newest commit, with any
    /// newer generations written and lost since.
    #[kani::proof]
    #[kani::unwind(10)]
    fn mounting_keeps_the_invariant() {
        let mut m = any_state();
        kani::assume(m.invariant());
        kani::assume(m.alloc_now == 0 && m.freed_now == 0 && m.used == m.newest().refs);
        let floor: u64 = kani::any();
        kani::assume(floor < u64::MAX);
        m.mount(floor);
        assert_invariant(&m);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sim::Rng;
    use std::collections::VecDeque;

    #[derive(Default)]
    struct Tally {
        writes: u64,
        /// Writes to a block that had been freed and released before.
        reused: u64,
        /// Mounts that landed below the newest commit.
        fallbacks: u64,
        /// Writes, after a fallback, to a block released before it.
        reused_after_fallback: u64,
    }

    /// One seeded run of `steps` operations: allocate, free, commit
    /// (clock mostly forward, sometimes backwards), and power cut with a
    /// mount on any protected commit. Checks the invariant after every
    /// step.
    fn run(seed: u64, steps: usize, t: &mut Tally) {
        let mut r = Rng::new(seed);
        let min_ns = [0, 0, 5, 40][r.below(4) as usize];
        let mut m = Model::new(min_ns);
        // The state right after each protected commit, oldest first.
        let mut after: VecDeque<Model> = VecDeque::from([m.clone()]);
        let (mut released, mut clock, mut fell_back) = (0u8, 0i64, false);
        for _ in 0..steps {
            let bit = 1 << r.below(BLOCKS as u64);
            match r.below(16) {
                0..=4 => {
                    if m.alloc(bit) {
                        t.writes += 1;
                        if released & bit != 0 {
                            t.reused += 1;
                            t.reused_after_fallback += fell_back as u64;
                        }
                    }
                }
                5..=8 => m.free(bit),
                9..=14 => {
                    clock += r.below(24) as i64 - 4;
                    released |= m.commit(clock);
                    after.push_back(m.clone());
                    if after.len() > KEEP {
                        after.pop_front();
                    }
                }
                _ => {
                    let i = r.below(after.len() as u64) as usize;
                    if i + 1 < after.len() {
                        t.fallbacks += 1;
                        fell_back = true;
                    }
                    let floor = m.floor;
                    m = after[i].clone();
                    m.mount(floor);
                    after.clear();
                    after.push_back(m.clone());
                }
            }
            assert!(m.invariant(), "seed {seed}: {:#b} {m:?}", m.violations());
        }
    }

    /// Long runs, beyond any bounded check. Set OFS_SEED to replay one.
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
        eprintln!(
            "{} writes, {} reused a released block ({} after a fallback), {} fallbacks",
            t.writes, t.reused, t.reused_after_fallback, t.fallbacks
        );
        assert!(t.reused > 1000 && t.reused_after_fallback > 100 && t.fallbacks > 1000);
    }

    /// The induction step on random states, not just reachable ones: a
    /// cheap companion to the Kani harnesses, over small generation
    /// numbers and extreme clock readings.
    #[test]
    fn random_states_keep_the_invariant() {
        const TIMES: [i64; 6] = [i64::MIN, -1, 0, 1, 7, i64::MAX];
        let mut r = Rng::new(1);
        let mut checked = 0u64;
        for _ in 0..3_000_000u64 {
            let mut m = Model::new([0, 1, 5, i64::MAX][r.below(4) as usize]);
            m.used = r.below(16) as u8;
            m.alloc_now = r.below(16) as u8 & m.used;
            m.freed_now = r.below(16) as u8;
            m.held_len = r.below(BATCHES as u64 + 1) as usize;
            for b in m.batches.iter_mut() {
                *b = Batch {
                    generation: r.below(25),
                    time_ns: TIMES[r.below(6) as usize],
                    set: r.below(16) as u8,
                };
            }
            m.kept_len = 1 + r.below(KEEP as u64) as usize;
            let g0 = r.below(5);
            let g1 = g0 + 1 + r.below(12);
            for (i, c) in m.kept.iter_mut().enumerate() {
                c.generation = if i == 0 { g0 } else { g1 + i as u64 - 1 };
                c.refs = r.below(16) as u8;
            }
            m.generation = m.newest().generation;
            m.floor = m.generation + if m.kept_len == 1 { r.below(3) } else { 0 };
            if !m.invariant() {
                continue;
            }
            checked += 1;
            let bit = 1 << r.below(BLOCKS as u64);
            match r.below(3) {
                0 => {
                    m.alloc(bit);
                }
                1 => m.free(bit),
                _ => {
                    m.commit(TIMES[r.below(6) as usize]);
                }
            }
            assert_eq!(m.violations(), 0);
        }
        assert!(checked > 10_000, "{checked}");
    }
}
