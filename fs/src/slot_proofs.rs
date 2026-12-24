//! Kani proofs that the superblock part of a commit is atomic: the real
//! [`Slots::commit`] is run against a model of the four slots, from any
//! state it can be in, with any write or flush failing.

use crate::error::Error;
use crate::superblock::{SlotOp, Slots};

/// What the four slots hold (bit per slot). A slot in neither `last` nor
/// `new` holds anything at all: an older commit, a torn copy, the rest of
/// a failed attempt.
struct Media {
    /// Durably holds the last commit.
    last: u8,
    /// Durably holds the commit being written.
    new: u8,
    /// Written since the last flush that worked: after a power cut now, it
    /// holds the old content, the new, or a mix.
    in_flight: u8,
    /// Of those, the ones whose write failed: even a flush does not say
    /// what they hold.
    unknown: u8,
    /// A flush has worked during this commit, so what its superblock
    /// points at is durable.
    flushed: bool,
    /// Slots a write failed on during this commit.
    failed: u8,
}

impl Media {
    /// Power may be cut at any moment. A slot with no write in flight must
    /// give mount the new commit or the last one.
    fn check(&self) {
        assert!((self.last | self.new) & !self.in_flight != 0);
    }

    /// One operation, which may fail.
    fn op(&mut self, op: SlotOp) -> bool {
        let ok: bool = kani::any();
        match op {
            SlotOp::Write(s) => {
                assert!(s < 4 && self.flushed);
                let bit = 1u8 << s;
                self.in_flight |= bit;
                if !ok {
                    self.unknown |= bit;
                    self.failed |= bit;
                }
                self.check();
            }
            SlotOp::Flush => {
                // Cut during the flush.
                self.check();
                // Whether it works or not, what a written slot held before
                // is gone or may be.
                self.last &= !self.in_flight;
                self.new &= !self.in_flight;
                if ok {
                    self.new |= self.in_flight & !self.unknown;
                }
                self.in_flight = 0;
                self.unknown = 0;
                self.flushed |= ok;
                self.check();
            }
        }
        ok
    }
}

/// Any state between two commits: at least one slot is known to have the
/// last commit, and what is known is true.
fn any_state() -> (Slots, Media) {
    let slots = Slots {
        dead: kani::any(),
        sure: kani::any(),
    };
    // Writes of a failed attempt may still sit in the device's cache.
    let left_over: u8 = kani::any();
    let media = Media {
        last: kani::any(),
        new: 0,
        in_flight: left_over,
        unknown: left_over,
        flushed: false,
        failed: 0,
    };
    kani::assume(media.last <= 0xf && left_over <= 0xf);
    kani::assume(valid(&slots, media.last & !left_over));
    (slots, media)
}

/// What holds between commits, given the slots that really have the last
/// one.
fn valid(slots: &Slots, last: u8) -> bool {
    slots.dead <= 0xf && slots.sure != 0 && slots.sure & (!last | slots.dead) == 0
}

/// From every state, whatever fails:
/// - no superblock is written before a flush has worked;
/// - at every moment some slot gives mount the last commit or the new one;
/// - an error leaves the last commit in place and known, so the next
///   attempt starts from a state this same proof covers;
/// - a slot is dead exactly if a write to it failed;
/// - success leaves the new commit durable and known, on two slots if
///   nothing failed (on every live one with `all_slots`), and again in a
///   covered state.
#[kani::proof]
#[kani::unwind(5)]
fn a_commit_is_atomic_on_the_slots() {
    let (mut slots, mut media) = any_state();
    let before = slots;
    let all_slots: bool = kani::any();
    let mut failures = 0u8;
    let r = slots.commit(kani::any(), all_slots, |op| {
        if media.op(op) {
            Ok(())
        } else {
            failures += 1;
            Err(Error::DeviceFailing)
        }
    });
    // Failed writes still in the device's cache may land at any time.
    let settled = |m: u8| m & !media.in_flight;
    assert!(slots.dead == before.dead | media.failed);
    match r {
        Ok(complete) => {
            assert!(valid(&slots, settled(media.new)));
            assert!(complete == (failures == 0));
            if complete {
                assert!(slots.sure.count_ones() >= 2);
                assert!(!all_slots || slots.sure == !slots.dead & 0xf);
            }
            kani::cover!(!complete && slots.sure.count_ones() == 1);
        }
        Err(_) => {
            assert!(valid(&slots, settled(media.last)));
            // Not one slot: a slot known to hold the new commit would make
            // it the last one.
            assert!(media.new == 0);
        }
    }
    // Trying dead slots again (a degraded volume does) stays covered too.
    slots.dead = 0;
    assert!(slots.sure != 0);
    kani::cover!(r.is_err() && failures == 0, "refused before any write");
    kani::cover!(r == Ok(true) && before.sure.count_ones() == 1);
}

/// With no slot dead and the previous commit on the other pair, a commit
/// that meets no failure writes its own pair and nothing else: two writes
/// and two flushes.
#[kani::proof]
#[kani::unwind(5)]
fn a_healthy_commit_writes_its_own_pair() {
    let generation: u64 = kani::any();
    let own = 0b0101u8 << (generation % 2);
    let mut slots = Slots {
        dead: 0,
        sure: own ^ 0xf,
    };
    let (mut wrote, mut writes, mut flushes) = (0u8, 0u8, 0u8);
    let r = slots.commit(generation, false, |op| {
        match op {
            SlotOp::Write(s) => {
                wrote |= 1 << s;
                writes += 1;
            }
            SlotOp::Flush => flushes += 1,
        }
        Ok(())
    });
    assert!(r == Ok(true));
    assert!(wrote == own && writes == 2 && flushes == 2);
    assert!(slots.sure == own);
}
