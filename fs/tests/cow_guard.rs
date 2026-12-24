//! Copy-on-write never overwrites a live block, checked on the real code.
//!
//! The Kani model (`src/cow_model.rs`) proves the quarantine rules keep
//! every protected commit's blocks away from the allocator. This test
//! checks the rest on the real filesystem: after every commit, fsck lists
//! every physical block the commit references (data, both copies of each
//! metadata block, the chunk table), and the device then refuses to let
//! any write touch a block of a *protected* commit unnoticed. Protected,
//! as in the model: the newest commit and the K commits before it, counted
//! along the chain the volume went through, across remounts, fallbacks and
//! commit attempts that failed.
//!
//! The workload: random operations, each followed by a commit (so every
//! commit's blocks are listed), with remounts, commits whose data or
//! superblock write fails once and is retried, and rounds where the drive
//! lies about flushes for 1 to K commits and then loses power, so mount
//! falls back and the volume keeps working from the older commit.

mod common;
use common::*;
use optimalfs::sim::{CrashDevice, Rng};
use optimalfs::*;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

const K: usize = 8;

#[derive(Default)]
struct Tally {
    commits: u64,
    /// Commits whose blocks fsck could not list (an operation committed
    /// internally and then changed more before the next commit).
    unlisted: u64,
    writes: u64,
    fallbacks: u64,
    /// Generation numbers used up by attempts that failed at a
    /// superblock slot.
    skipped: u64,
    /// Writes to a block that an older, no longer protected commit
    /// referenced: shows the guard ran while blocks were being reused.
    reused_writes: u64,
}

struct Guard {
    /// Blocks each listed commit references.
    sets: BTreeMap<u64, BTreeSet<u64>>,
    /// Protected commits, oldest first, by generation. One made inside an
    /// operation could not be listed and is not in `sets`.
    kept: VecDeque<u64>,
    /// Every block any listed commit referenced.
    ever: BTreeSet<u64>,
    /// The device's superblock write count when the guard was armed.
    armed_at: u64,
    /// Failures injected on this mount.
    failed: u32,
}

impl Guard {
    fn new(h: &mut Harness, t: &mut Tally) -> Guard {
        let mut g = Guard {
            sets: BTreeMap::new(),
            kept: VecDeque::new(),
            ever: BTreeSet::new(),
            armed_at: 0,
            failed: 0,
        };
        g.check(h, "format", t);
        g
    }

    /// No write since the last check touched a protected block; then lists
    /// a new commit and protects it.
    fn check(&mut self, h: &mut Harness, what: &str, t: &mut Tally) {
        self.verify_hits(h, what);
        let g = h.fs().generation();
        let made = h.fs().device_mut().sb_writes - self.armed_at;
        if made > 0 {
            // Commits made inside the operation before the last one. No
            // failures are injected there, so no number is skipped.
            for back in (1..made).rev() {
                self.kept.push_back(g - back);
                t.commits += 1;
                t.unlisted += 1;
            }
            t.commits += 1;
            match fsck::check(h.fs(), false) {
                Ok(rep) => {
                    assert!(rep.ok(), "{what}: fsck: {:#?}", rep.errors);
                    self.ever.extend(rep.live_blocks.iter().copied());
                    self.sets.insert(g, rep.live_blocks);
                }
                Err(Error::Invalid(_)) => t.unlisted += 1,
                Err(e) => panic!("{what}: fsck failed: {e:?}"),
            }
            self.kept.push_back(g);
            while self.kept.len() > K + 1 {
                self.kept.pop_front();
            }
        }
        self.arm(h);
    }

    fn verify_hits(&mut self, h: &mut Harness, what: &str) {
        // A write issued after j more superblock writes belongs to a
        // later transaction (an operation can commit internally), for
        // which the oldest j protected commits have dropped out.
        let dev = h.fs().device_mut();
        let hits = std::mem::take(&mut dev.guard_hits);
        let bad: Vec<(u64, u64)> = hits
            .into_iter()
            .filter(|&(b, at)| {
                let j = (at - self.armed_at) as usize;
                self.kept
                    .iter()
                    .skip(j)
                    .any(|g| self.sets.get(g).is_some_and(|s| s.contains(&b)))
            })
            .collect();
        assert!(
            bad.is_empty(),
            "{what}: writes to blocks of protected commits {:?}: {:?}",
            self.kept,
            &bad[..bad.len().min(20)]
        );
    }

    /// Mount landed on commit `g`: everything newer is gone, the commits
    /// before it stay protected.
    fn mounted(&mut self, h: &mut Harness, what: &str) {
        self.verify_hits(h, what);
        let g = h.fs().generation();
        // The numbers of lost commits can be used again.
        self.sets.retain(|&k, _| k <= g);
        while self.kept.back().is_some_and(|k| *k != g) {
            self.kept.pop_back();
        }
        assert!(!self.kept.is_empty(), "{what}: mounted unknown commit {g}");
        self.failed = 0;
        self.arm(h);
    }

    fn arm(&mut self, h: &mut Harness) {
        let mut guard = BTreeSet::new();
        for g in &self.kept {
            if let Some(s) = self.sets.get(g) {
                guard.extend(s.iter().copied());
            }
        }
        let dev = h.fs().device_mut();
        dev.guard = guard;
        self.armed_at = dev.sb_writes;
    }
}

/// A failure to inject into one commit.
enum Fail {
    /// Every write to this superblock slot (a block number).
    Slot(u64),
    /// The commit's n-th write request, once.
    Write(u64),
}

/// Applies `op`, then commits, with `fail` injected into the commit.
fn step(h: &mut Harness, gd: &mut Guard, op: &Op, fail: Option<Fail>, what: &str, t: &mut Tally) {
    // Blocks an older commit referenced that are no longer protected.
    let before: BTreeSet<u64> = gd
        .ever
        .difference(&h.fs().device_mut().guard)
        .copied()
        .collect();
    h.fs().device_mut().trace = Some(Vec::new());
    h.apply(op).unwrap();
    gd.check(h, what, t);
    // Few failures per mount: a failed data write condemns its
    // neighbourhood and a failed slot is not used again, and a volume that
    // runs out of either stops committing.
    if matches!(op, Op::Remount) {
        gd.failed = 0;
    }
    let g = h.fs().generation();
    let faults = &mut h.fs().device_mut().faults;
    match fail {
        Some(Fail::Slot(b)) if gd.failed == 0 => {
            faults.bad_blocks.insert(b);
            gd.failed += 1;
        }
        Some(Fail::Write(n)) if gd.failed < 2 => {
            let at = h.fs().device_mut().writes + n;
            h.fs().device_mut().faults.fail_write_at = Some(at);
            gd.failed += 1;
        }
        _ => {}
    }
    h.apply(&Op::Commit).unwrap();
    let faults = &mut h.fs().device_mut().faults;
    faults.fail_write_at = None;
    faults.bad_blocks.clear();
    t.skipped += h.fs().generation().saturating_sub(g + 1);
    let trace = h.fs().device_mut().trace.take().unwrap_or_default();
    t.writes += trace.len() as u64;
    t.reused_writes += trace
        .iter()
        .filter(|&&(b, n)| before.range(b..b + n).next().is_some())
        .count() as u64;
    gd.check(h, what, t);
}

fn case(seed: u64, enc: bool, t: &mut Tally) {
    let mut h = Harness::new(4096, enc, seed).unwrap();
    let mut r = Rng::new(seed);
    let mut gd = Guard::new(&mut h, t);
    let honest_cfg = GenCfg::default();
    let lying_cfg = GenCfg {
        remounts: false,
        ..Default::default()
    };
    for round in 0..4u64 {
        for i in 0..40 {
            let op = gen_op(&mut r, &h.model, &honest_cfg);
            let fail = match r.below(8) {
                0 => Some(Fail::Slot([0, 1, 4094, 4095][r.below(4) as usize])),
                1 => Some(Fail::Write(r.below(6))),
                _ => None,
            };
            step(
                &mut h,
                &mut gd,
                &op,
                fail,
                &format!("seed {seed:#x} round {round} op {i}"),
                t,
            );
        }
        // The drive lies for 1 to K commits, then loses power.
        let honest = h.fs().generation();
        h.fs().device_mut().lying_flush = true;
        let lies = 1 + r.below(K as u64);
        let mut n = 0;
        while h.fs().generation() < honest + lies {
            let op = gen_op(&mut r, &h.model, &lying_cfg);
            step(
                &mut h,
                &mut gd,
                &op,
                None,
                &format!("seed {seed:#x} round {round} lie {n}"),
                t,
            );
            n += 1;
            assert!(n < 1000);
        }
        let newest = h.fs().generation();
        if newest > honest + K as u64 {
            return; // an operation committed twice and overshot K: out of contract
        }
        let mut dev = h.fs.take().unwrap().into_device();
        dev.lying_flush = false;
        let img = dev.lost_writes_image();
        let crashed = CrashDevice::from_image(img, seed ^ round);
        let fs = Filesystem::mount(
            crashed,
            &mount_opts(enc),
            &mut Rng::new(seed ^ 0x11e ^ round),
            Box::new(ZeroClock),
        )
        .unwrap_or_else(|e| panic!("seed {seed:#x} round {round}: mount failed: {e:?}"));
        let g = fs.generation();
        assert!(g >= honest && g <= newest, "seed {seed:#x}: mounted {g}");
        if fs.recovery_stats().is_some_and(|s| !s.damaged.is_empty()) {
            return; // damaged files are reported; the volume model is gone
        }
        if g < newest {
            t.fallbacks += 1;
        }
        let want = h.committed.get(&g).unwrap().clone();
        h = Harness::from_mounted(fs, want, enc, seed ^ round);
        gd.mounted(&mut h, "mount after power cut");
    }
}

#[test]
fn writes_never_touch_a_protected_commit() {
    let base = base_seed() ^ 0xc0_4a5d;
    let mut t = Tally::default();
    for i in 0..scale().max(1) * 6 {
        let seed = base ^ (i * 0x9e37_79b9);
        case(seed, i % 2 == 1, &mut t);
    }
    eprintln!(
        "cow guard: {} commits ({} unlisted), {} writes checked, {} fallbacks, {} failed superblock writes, {} writes reused blocks of older commits",
        t.commits, t.unlisted, t.writes, t.fallbacks, t.skipped, t.reused_writes
    );
    assert!(t.unlisted * 10 < t.commits, "too many unlisted commits");
    assert!(t.fallbacks >= 3, "too few fallbacks");
    assert!(t.skipped >= 5, "too few superblock failures");
    assert!(t.reused_writes > 100, "too little reuse");
}
