//! The loader state and the A/B slot choice (boot.md, "The system image"
//! and "Boot counting"; DESIGN.md item 3).
//!
//! The state lives in two non-volatile UEFI variables. The loader reads the
//! valid one with the higher version and writes the next state to the
//! other, so a power cut during a write leaves the previous state intact.
//! The state is not trusted for security: the worst a corrupted or
//! root-written state can do is pick the other slot or the recovery image,
//! both signed and above the floor.
//!
//! Record (little-endian, `LEN` bytes):
//!
//! ```text
//!   0   8  magic "OPTBST01"
//!   8   8  version (higher wins)
//!  16   1  active slot: 0 = A, 1 = B
//!  17   1  slot A tries left (0..=3)
//!  18   1  slot B tries left (0..=3)
//!  19   1  slot A flags: bit 0 good, bit 1 bad
//!  20   1  slot B flags
//!  21   1  loader tries left (0..=3), for the update client
//!  22   1  hibernation image's slot: 0 none, 1 A, 2 B
//!  23   1  SRK name length (0..=66)
//!  24   8  pending "commit SVN n" request (0 = none)
//!  32   8  RTC offset to UTC, seconds (i64)
//!  40  66  SRK name (bytes past its length are zero)
//! 106   6  zero
//! 112  32  PK digest of the last good boot
//! 144  32  KEK digest
//! 176  32  db digest
//! 208  44  zero
//! 252   4  CRC-32C of bytes 0..252
//! ```
//!
//! Every reserved byte must be zero and every field in range, or the record
//! is invalid: a later format gets a new magic.

use crate::protocol as lp;

pub const LEN: usize = 256;
pub const MAGIC: &[u8; 8] = b"OPTBST01";
/// Boot attempts a slot gets before the loader gives up on it.
pub const MAX_TRIES: u8 = 3;
pub const MAX_SRK_NAME: usize = 66;

const GOOD: u8 = 1;
const BAD: u8 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slot {
    A,
    B,
}

impl Slot {
    pub fn other(self) -> Slot {
        match self {
            Slot::A => Slot::B,
            Slot::B => Slot::A,
        }
    }
    fn index(self) -> usize {
        self as usize
    }
    pub fn name(self) -> &'static str {
        match self {
            Slot::A => "A",
            Slot::B => "B",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct State {
    pub version: u64,
    pub active: Slot,
    /// Tries left, per slot (index 0 = A).
    pub tries: [u8; 2],
    pub good: [bool; 2],
    pub bad: [bool; 2],
    pub loader_tries: u8,
    pub hibernate: Option<Slot>,
    pub commit_svn: u64,
    pub rtc_offset: i64,
    pub srk_name_len: u8,
    pub srk_name: [u8; MAX_SRK_NAME],
    pub pk: [u8; 32],
    pub kek: [u8; 32],
    pub db: [u8; 32],
}

impl State {
    /// The state when neither variable is valid: slot A active with every
    /// try left, nothing known good.
    pub const fn initial() -> State {
        State {
            version: 0,
            active: Slot::A,
            tries: [MAX_TRIES; 2],
            good: [false; 2],
            bad: [false; 2],
            loader_tries: MAX_TRIES,
            hibernate: None,
            commit_svn: 0,
            rtc_offset: 0,
            srk_name_len: 0,
            srk_name: [0; MAX_SRK_NAME],
            pk: [0; 32],
            kek: [0; 32],
            db: [0; 32],
        }
    }

    pub fn encode(&self) -> [u8; LEN] {
        let mut b = [0u8; LEN];
        b[0..8].copy_from_slice(MAGIC);
        b[8..16].copy_from_slice(&self.version.to_le_bytes());
        b[16] = self.active as u8;
        b[17] = self.tries[0];
        b[18] = self.tries[1];
        for i in 0..2 {
            b[19 + i] = (if self.good[i] { GOOD } else { 0 }) | (if self.bad[i] { BAD } else { 0 });
        }
        b[21] = self.loader_tries;
        b[22] = match self.hibernate {
            None => 0,
            Some(Slot::A) => 1,
            Some(Slot::B) => 2,
        };
        b[23] = self.srk_name_len;
        b[24..32].copy_from_slice(&self.commit_svn.to_le_bytes());
        b[32..40].copy_from_slice(&self.rtc_offset.to_le_bytes());
        b[40..106].copy_from_slice(&self.srk_name);
        b[112..144].copy_from_slice(&self.pk);
        b[144..176].copy_from_slice(&self.kek);
        b[176..208].copy_from_slice(&self.db);
        let crc = crc32c(&b[..252]);
        b[252..256].copy_from_slice(&crc.to_le_bytes());
        b
    }

    /// Parses a record, refusing anything that is not exactly what `encode`
    /// writes for some valid state.
    pub fn decode(b: &[u8]) -> Option<State> {
        if b.len() != LEN || &b[0..8] != MAGIC {
            return None;
        }
        let le64 = |o: usize| u64::from_le_bytes(b[o..o + 8].try_into().unwrap());
        if crc32c(&b[..252]) != u32::from_le_bytes(b[252..256].try_into().unwrap()) {
            return None;
        }
        let active = match b[16] {
            0 => Slot::A,
            1 => Slot::B,
            _ => return None,
        };
        let hibernate = match b[22] {
            0 => None,
            1 => Some(Slot::A),
            2 => Some(Slot::B),
            _ => return None,
        };
        let srk_len = b[23] as usize;
        if b[17] > MAX_TRIES
            || b[18] > MAX_TRIES
            || b[21] > MAX_TRIES
            || (b[19] | b[20]) & !(GOOD | BAD) != 0
            || srk_len > MAX_SRK_NAME
            || b[40 + srk_len..112].iter().any(|&x| x != 0)
            || b[208..252].iter().any(|&x| x != 0)
        {
            return None;
        }
        Some(State {
            version: le64(8),
            active,
            tries: [b[17], b[18]],
            good: [b[19] & GOOD != 0, b[20] & GOOD != 0],
            bad: [b[19] & BAD != 0, b[20] & BAD != 0],
            loader_tries: b[21],
            hibernate,
            commit_svn: le64(24),
            rtc_offset: le64(32) as i64,
            srk_name_len: srk_len as u8,
            srk_name: b[40..106].try_into().unwrap(),
            pk: b[112..144].try_into().unwrap(),
            kek: b[144..176].try_into().unwrap(),
            db: b[176..208].try_into().unwrap(),
        })
    }

    /// The slot can still be booted: not marked bad, and either known good
    /// or with a try left.
    pub fn usable(&self, s: Slot) -> bool {
        let i = s.index();
        !self.bad[i] && (self.good[i] || self.tries[i] > 0)
    }
}

/// Which of the two variables holds the current state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Var {
    First,
    Second,
}

impl Var {
    pub fn other(self) -> Var {
        match self {
            Var::First => Var::Second,
            Var::Second => Var::First,
        }
    }
}

/// The current state from the two variables (`None` when a variable is
/// missing or unreadable), and the variable the next write goes to: the one
/// the current state did not come from. Neither valid gives the initial
/// state, written to the first variable. Equal versions (which the loader
/// never writes) resolve to the first.
pub fn current(first: Option<&[u8]>, second: Option<&[u8]>) -> (State, Var) {
    let a = first.and_then(State::decode);
    let b = second.and_then(State::decode);
    match (a, b) {
        (Some(a), Some(b)) if b.version > a.version => (b, Var::First),
        (Some(a), _) => (a, Var::Second),
        (None, Some(b)) => (b, Var::First),
        (None, None) => (State::initial(), Var::First),
    }
}

/// What to boot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Slot(Slot),
    /// Both slots used up or bad: the recovery image.
    Recovery,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    /// The active slot is known good.
    Good,
    /// The active slot is on trial: one try used.
    Trial,
    /// The active slot is bad or out of tries; the other one is usable.
    Fallback,
    /// Resuming from hibernation, in the slot that made the image.
    Resume,
    /// Neither slot is usable.
    BothFailed,
    /// The version counter is at its maximum, so no newer state can be
    /// written: handled as a failed write.
    VersionExhausted,
    /// The first choice was below the floor set by a newer image
    /// (`redirect`), which booted instead.
    Newer,
    /// The first choice could not boot: its config or files are damaged, or
    /// it is below the floor.
    Unusable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Decision {
    pub target: Target,
    pub why: Why,
    /// The state to write before reading any file, if it changed.
    pub write: Option<State>,
}

/// The slot choice for a normal boot (DESIGN.md item 3): boot the active
/// slot if it is good; if it is on trial, use one try and write that before
/// reading anything; if it is bad or out of tries, make the other slot
/// active if it is usable (trying it the same way); otherwise boot the
/// recovery image. A pending hibernation image boots the slot that made it,
/// leaving tries and flags alone.
pub fn decide(s: &State) -> Decision {
    if let Some(h) = s.hibernate
        && !s.bad[h.index()]
    {
        return Decision {
            target: Target::Slot(h),
            why: Why::Resume,
            write: None,
        };
    }
    let (slot, why) = if s.usable(s.active) {
        (s.active, None)
    } else if s.usable(s.active.other()) {
        (s.active.other(), Some(Why::Fallback))
    } else {
        return Decision {
            target: Target::Recovery,
            why: Why::BothFailed,
            write: None,
        };
    };
    let i = slot.index();
    let mut next = *s;
    next.active = slot;
    if !s.good[i] {
        next.tries[i] -= 1;
    }
    let why = why.unwrap_or(if s.good[i] { Why::Good } else { Why::Trial });
    let write = if next == *s {
        None
    } else if let Some(v) = s.version.checked_add(1) {
        next.version = v;
        Some(next)
    } else {
        return Decision {
            target: on_write_failed(s),
            why: Why::VersionExhausted,
            write: None,
        };
    };
    Decision {
        target: Target::Slot(slot),
        why,
        write,
    }
}

/// When the state write fails (variable store full or worn), boot the slot
/// last marked good, never a slot on trial; with none good, the recovery
/// image. The active slot wins a tie.
pub fn on_write_failed(s: &State) -> Target {
    for slot in [s.active, s.active.other()] {
        if s.good[slot.index()] && !s.bad[slot.index()] {
            return Target::Slot(slot);
        }
    }
    Target::Recovery
}

/// Whether this boot could boot `slot`, so whether its config counts
/// towards the floor when there is no TPM counter or floor variable
/// (`svn::floor`). A slot that is bad or out of tries does not count: a
/// security update that hangs must not lock out the slot it falls back to.
/// Neither does a slot on trial when the state cannot be written, since its
/// try could not be counted. The state is no weaker than the rest of that
/// rule: whoever can forge it can also delete the newer config.
pub fn countable(s: &State, slot: Slot, can_write: bool) -> bool {
    let i = slot.index();
    s.usable(slot) && (s.good[i] || can_write)
}

/// Booting `to` in place of this boot's first choice. `old` is the state
/// whose tries to go on from and `stored_version` the version now in the
/// variables. For a first choice that a newer image overrules, `old` is the
/// state read at the start of the boot, so the first choice gets its try
/// back; for one that could not boot it is the state now stored, so the try
/// stays used and a damaged slot on trial runs out of them. Returns the
/// state to boot from and what to write first: `to` uses a try if it is on
/// trial. None if `to` cannot boot.
pub fn redirect(old: &State, stored_version: u64, to: Slot) -> Option<(State, Option<State>)> {
    let from = State {
        version: stored_version,
        active: to,
        hibernate: None,
        ..*old
    };
    let d = decide(&from);
    (d.target == Target::Slot(to) && matches!(d.why, Why::Good | Why::Trial))
        .then_some((from, d.write))
}

/// The state to write when the person picked a safe-mode entry, whose boots
/// leave the tries alone: `written` with the try `slot` just used given
/// back. None if there is nothing to give back (no try was used, or the
/// version is at its maximum).
pub fn give_back(written: &State, slot: Slot) -> Option<State> {
    let i = slot.index();
    if written.good[i] || written.tries[i] >= MAX_TRIES {
        return None;
    }
    let mut s = *written;
    s.version = s.version.checked_add(1)?;
    s.tries[i] += 1;
    Some(s)
}

/// The state to write once a "commit SVN n" request is settled: `stored`
/// without it. None if the version is at its maximum.
pub fn clear_request(stored: &State) -> Option<State> {
    Some(State {
        version: stored.version.checked_add(1)?,
        commit_svn: 0,
        ..*stored
    })
}

/// Whether an earlier boot seems to have failed, so the menu offers safe
/// mode: this one is a fallback, or `slot` is on trial and has already used
/// a try in `before`, the state before this boot's own try.
pub fn after_failure(before: &State, slot: Slot, why: Option<Why>) -> bool {
    let i = slot.index();
    matches!(why, Some(Why::Fallback | Why::Unusable))
        || !before.good[i] && before.tries[i] < MAX_TRIES
}

/// What the kernel is told about this boot (`protocol::BootSlot`): the
/// target, why (None: the state write failed), the state now in the
/// variables (`written`, or `old` when nothing was written) and, for
/// recovery, which copy booted (0 = recovery-1, 1 = recovery-2).
pub fn booted(
    old: &State,
    target: Target,
    why: Option<Why>,
    written: Option<State>,
    recovery_copy: usize,
) -> lp::BootSlot {
    let now = written.unwrap_or(*old);
    let reason = match why {
        None => lp::BOOT_REASON_WRITE_FAILED,
        Some(Why::Good) => lp::BOOT_REASON_GOOD,
        Some(Why::Trial) => lp::BOOT_REASON_TRIAL,
        Some(Why::Fallback) => lp::BOOT_REASON_FALLBACK,
        Some(Why::Resume) => lp::BOOT_REASON_RESUME,
        Some(Why::BothFailed) => lp::BOOT_REASON_BOTH_FAILED,
        Some(Why::VersionExhausted) => lp::BOOT_REASON_VERSION_EXHAUSTED,
        Some(Why::Newer) => lp::BOOT_REASON_NEWER,
        Some(Why::Unusable) => lp::BOOT_REASON_UNUSABLE,
    };
    let (slot, tries_left) = match target {
        Target::Slot(s) => (
            match s {
                Slot::A => lp::BOOT_SLOT_A,
                Slot::B => lp::BOOT_SLOT_B,
            },
            now.tries[s.index()] as u64,
        ),
        Target::Recovery if recovery_copy == 0 => (lp::BOOT_SLOT_RECOVERY_1, 0),
        Target::Recovery => (lp::BOOT_SLOT_RECOVERY_2, 0),
    };
    lp::BootSlot {
        slot,
        reason,
        state_version: now.version,
        tries_left,
        ..lp::BootSlot::NONE
    }
}

/// CRC-32C (Castagnoli, reflected polynomial 0x82F63B78), bitwise.
pub fn crc32c(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &byte in data {
        crc ^= byte as u32;
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0x82f6_3b78 & (crc & 1).wrapping_neg());
        }
    }
    !crc
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use crate::fuzzkit;
    use std::vec::Vec;

    fn st(active: Slot, tries: [u8; 2], good: [bool; 2], bad: [bool; 2]) -> State {
        State {
            version: 7,
            active,
            tries,
            good,
            bad,
            ..State::initial()
        }
    }

    #[test]
    fn clear_request_hand_worked() {
        let mut s = State::initial();
        (s.version, s.commit_svn, s.tries, s.good) = (9, 3, [2, 1], [true, false]);
        let c = clear_request(&s).unwrap();
        assert_eq!((c.version, c.commit_svn), (10, 0));
        // Nothing else changes.
        assert_eq!(
            State {
                version: 9,
                commit_svn: 3,
                ..c
            },
            s
        );
        s.version = u64::MAX;
        assert_eq!(clear_request(&s), None);
    }

    #[test]
    fn crc32c_check_value() {
        // The standard check value for "123456789" (RFC 3720, B.4).
        assert_eq!(crc32c(b"123456789"), 0xe306_9283);
        assert_eq!(crc32c(b""), 0);
        assert_eq!(crc32c(&[0u8; 32]), 0x8a91_36aa);
    }

    #[test]
    fn encode_layout_hand_worked() {
        let mut s = st(Slot::B, [1, 3], [true, false], [false, true]);
        s.version = 0x0102_0304_0506_0708;
        s.loader_tries = 2;
        s.hibernate = Some(Slot::A);
        s.commit_svn = 9;
        s.rtc_offset = -28800;
        s.srk_name_len = 34;
        s.srk_name[..34].fill(0x5a);
        s.pk = [1; 32];
        s.kek = [2; 32];
        s.db = [3; 32];
        let b = s.encode();
        assert_eq!(&b[0..8], b"OPTBST01");
        assert_eq!(&b[8..16], &[8, 7, 6, 5, 4, 3, 2, 1]);
        assert_eq!(&b[16..24], &[1, 1, 3, 1, 2, 2, 1, 34]);
        assert_eq!(&b[24..32], &9u64.to_le_bytes());
        assert_eq!(&b[32..40], &(-28800i64).to_le_bytes());
        assert!(b[40..74].iter().all(|&x| x == 0x5a));
        assert!(b[74..112].iter().all(|&x| x == 0));
        assert!(b[112..144].iter().all(|&x| x == 1));
        assert!(b[144..176].iter().all(|&x| x == 2));
        assert!(b[176..208].iter().all(|&x| x == 3));
        assert!(b[208..252].iter().all(|&x| x == 0));
        assert_eq!(&b[252..], &crc32c(&b[..252]).to_le_bytes());
        assert_eq!(State::decode(&b), Some(s));
    }

    /// Re-seals a hand-edited record so only the edit is under test.
    fn reseal(mut b: [u8; LEN]) -> [u8; LEN] {
        let c = crc32c(&b[..252]);
        b[252..].copy_from_slice(&c.to_le_bytes());
        b
    }

    #[test]
    fn decode_refuses_out_of_range() {
        let good = st(Slot::A, [3, 3], [true, false], [false, false]).encode();
        assert!(State::decode(&good).is_some());
        assert!(State::decode(&good[..LEN - 1]).is_none());
        let mut long = good.to_vec();
        long.push(0);
        assert!(State::decode(&long).is_none());
        let edits: &[(usize, u8)] = &[
            (0, b'X'),  // magic
            (16, 2),    // active
            (17, 4),    // tries A
            (18, 0xff), // tries B
            (19, 4),    // flag bit 2
            (20, 0x80), // flag bit 7
            (21, 4),    // loader tries
            (22, 3),    // hibernate
            (23, 67),   // SRK name length
            (40, 1),    // SRK name byte past length 0
            (106, 1),   // reserved
            (111, 1),   // reserved
            (208, 1),   // reserved
            (251, 1),   // reserved
        ];
        for &(at, v) in edits {
            let mut b = good;
            b[at] = v;
            assert!(
                State::decode(&reseal(b)).is_none(),
                "byte {at} = {v:#x} accepted"
            );
        }
        // The same edits without resealing fail on the CRC alone; the CRC
        // itself must match.
        let mut b = good;
        b[252] ^= 1;
        assert!(State::decode(&b).is_none());
        // In-range values pass once resealed.
        for &(at, v) in &[(16usize, 1u8), (17, 0), (19, 3), (22, 2), (23, 66), (21, 0)] {
            let mut b = good;
            b[at] = v;
            assert!(
                State::decode(&reseal(b)).is_some(),
                "byte {at} = {v:#x} refused"
            );
        }
    }

    #[test]
    fn current_picks_valid_newest() {
        let mut s1 = st(Slot::A, [3, 3], [true, false], [false, false]);
        let mut s2 = s1;
        s1.version = 4;
        s2.version = 5;
        s2.active = Slot::B;
        let (e1, e2) = (s1.encode(), s2.encode());
        assert_eq!(current(Some(&e1), Some(&e2)), (s2, Var::First));
        assert_eq!(current(Some(&e2), Some(&e1)), (s2, Var::Second));
        assert_eq!(current(Some(&e1), None), (s1, Var::Second));
        assert_eq!(current(None, Some(&e1)), (s1, Var::First));
        let mut torn = e2;
        torn[100] ^= 0x10;
        assert_eq!(current(Some(&e1), Some(&torn)), (s1, Var::Second));
        assert_eq!(
            current(Some(&torn), Some(&torn)),
            (State::initial(), Var::First)
        );
        assert_eq!(current(None, None), (State::initial(), Var::First));
        // Equal versions: the first.
        assert_eq!(current(Some(&e1), Some(&e1)), (s1, Var::Second));
    }

    #[test]
    fn decide_hand_worked() {
        use Slot::{A, B};
        let d = decide(&st(A, [3, 3], [true, false], [false, false]));
        assert_eq!(
            (d.target, d.why, d.write),
            (Target::Slot(A), Why::Good, None)
        );
        // Trial: one try used, written first.
        let s = st(B, [3, 3], [true, false], [false, false]);
        let d = decide(&s);
        assert_eq!((d.target, d.why), (Target::Slot(B), Why::Trial));
        let w = d.write.unwrap();
        assert_eq!((w.tries, w.version, w.active), ([3, 2], 8, B));
        // Out of tries: back to A, written.
        let d = decide(&st(B, [3, 0], [true, false], [false, false]));
        assert_eq!((d.target, d.why), (Target::Slot(A), Why::Fallback));
        assert_eq!(d.write.unwrap().active, A);
        assert_eq!(d.write.unwrap().tries, [3, 0]);
        // Marked bad by the kernel, even with tries left or marked good.
        let d = decide(&st(B, [3, 3], [true, true], [false, true]));
        assert_eq!((d.target, d.why), (Target::Slot(A), Why::Fallback));
        // Fallback to a slot on trial uses one of its tries.
        let d = decide(&st(A, [0, 2], [false, false], [false, false]));
        assert_eq!((d.target, d.why), (Target::Slot(B), Why::Fallback));
        assert_eq!(d.write.unwrap().tries, [0, 1]);
        // Both used up or bad: recovery, nothing written.
        for s in [
            st(A, [0, 0], [false, false], [false, false]),
            st(B, [3, 3], [true, true], [true, true]),
            st(A, [0, 3], [false, true], [false, true]),
        ] {
            assert_eq!(
                decide(&s),
                Decision {
                    target: Target::Recovery,
                    why: Why::BothFailed,
                    write: None
                }
            );
        }
        // Hibernation resumes its own slot, nothing written, even on trial
        // or out of tries; a bad slot's image is ignored.
        let mut s = st(A, [3, 0], [true, false], [false, false]);
        s.hibernate = Some(B);
        assert_eq!(
            decide(&s),
            Decision {
                target: Target::Slot(B),
                why: Why::Resume,
                write: None
            }
        );
        s.bad[1] = true;
        assert_eq!(decide(&s).why, Why::Good);
        // The initial state: A on trial.
        let d = decide(&State::initial());
        assert_eq!(
            (
                d.target,
                d.why,
                d.write.unwrap().tries,
                d.write.unwrap().version
            ),
            (Target::Slot(A), Why::Trial, [2, 3], 1)
        );
        // No newer version can be written: as a failed write.
        let mut s = st(B, [3, 2], [true, false], [false, false]);
        s.version = u64::MAX;
        assert_eq!(
            decide(&s),
            Decision {
                target: Target::Slot(A),
                why: Why::VersionExhausted,
                write: None
            }
        );
        s.good = [true, true];
        assert_eq!(decide(&s).write, None);
        assert_eq!(decide(&s).why, Why::Good);
    }

    #[test]
    fn write_failure_boots_last_good() {
        use Slot::{A, B};
        assert_eq!(
            on_write_failed(&st(B, [3, 2], [true, false], [false, false])),
            Target::Slot(A)
        );
        assert_eq!(
            on_write_failed(&st(B, [3, 2], [true, true], [false, false])),
            Target::Slot(B)
        );
        assert_eq!(
            on_write_failed(&st(A, [3, 2], [true, true], [false, false])),
            Target::Slot(A)
        );
        assert_eq!(
            on_write_failed(&st(A, [3, 3], [false, false], [false, false])),
            Target::Recovery
        );
        assert_eq!(
            on_write_failed(&st(A, [3, 3], [true, false], [true, false])),
            Target::Recovery
        );
    }

    /// The DESIGN.md test, run on the state machine: a new slot whose
    /// kernel hangs before user space is left after its tries, with the
    /// machine back on the old slot, and nothing ever boots a slot on trial
    /// more than MAX_TRIES times.
    #[test]
    fn hanging_update_falls_back() {
        let mut s = st(Slot::B, [3, 3], [true, false], [false, false]);
        let mut boots_b = 0;
        for _ in 0..10 {
            let d = decide(&s);
            if let Some(w) = d.write {
                s = w;
            }
            if d.target == Target::Slot(Slot::B) {
                boots_b += 1; // hangs: never marked good
            }
        }
        assert_eq!(boots_b, 3);
        assert_eq!(decide(&s).target, Target::Slot(Slot::A));
        assert_eq!(s.active, Slot::A);
    }

    #[test]
    fn fuzz_decode_only_what_encode_writes() {
        fuzzkit::run("bootstate-decode", 0xb57a, |rng| {
            let mut b: Vec<u8> = if rng.below(2) == 0 {
                random_state(rng).encode().to_vec()
            } else {
                (0..LEN).map(|_| rng.next() as u8).collect()
            };
            if rng.below(2) == 0 {
                fuzzkit::mutate(rng, &mut b);
            }
            if let Some(s) = State::decode(&b) {
                assert_eq!(&s.encode()[..], &b[..]);
            }
        });
    }

    fn random_state(rng: &mut crate::testrng::Rng) -> State {
        let slot = |r: u64| if r == 0 { Slot::A } else { Slot::B };
        let mut s = State {
            version: match rng.below(3) {
                0 => u64::MAX - rng.below(2),
                _ => rng.below(100),
            },
            active: slot(rng.below(2)),
            tries: [rng.below(4) as u8, rng.below(4) as u8],
            good: [rng.below(2) == 0, rng.below(2) == 0],
            bad: [rng.below(4) == 0, rng.below(4) == 0],
            loader_tries: rng.below(4) as u8,
            hibernate: match rng.below(4) {
                0 => Some(slot(rng.below(2))),
                _ => None,
            },
            commit_svn: rng.next(),
            rtc_offset: rng.next() as i64,
            srk_name_len: rng.below(MAX_SRK_NAME as u64 + 1) as u8,
            ..State::initial()
        };
        for i in 0..s.srk_name_len as usize {
            s.srk_name[i] = rng.next() as u8;
        }
        s.pk[0] = rng.next() as u8;
        s.db[31] = rng.next() as u8;
        s
    }

    /// decide() against the rules written out the plain way.
    #[test]
    fn fuzz_decide_matches_model() {
        fuzzkit::run("bootstate-decide", 0xdec1, |rng| {
            let s = random_state(rng);
            let d = decide(&s);
            let ok =
                |x: Slot| !s.bad[x as usize] && (s.good[x as usize] || s.tries[x as usize] > 0);
            // Model.
            let (target, uses_try) = match s.hibernate {
                Some(h) if !s.bad[h as usize] => (Target::Slot(h), false),
                _ if ok(s.active) => (Target::Slot(s.active), !s.good[s.active as usize]),
                _ if ok(s.active.other()) => {
                    let o = s.active.other();
                    (Target::Slot(o), !s.good[o as usize])
                }
                _ => (Target::Recovery, false),
            };
            let changes = uses_try
                || matches!(target, Target::Slot(t) if t != s.active && d.why != Why::Resume);
            if changes && s.version == u64::MAX {
                assert_eq!(d.target, on_write_failed(&s));
                assert_eq!((d.why, d.write), (Why::VersionExhausted, None));
                return;
            }
            assert_eq!(d.target, target, "{s:?}");
            assert_eq!(d.write.is_some(), changes, "{s:?} {d:?}");
            if let Some(w) = d.write {
                // Only the version, the active slot and one try move.
                let Target::Slot(t) = target else { panic!() };
                let mut want = s;
                want.version = s.version + 1;
                want.active = t;
                if uses_try {
                    want.tries[t as usize] -= 1;
                }
                assert_eq!(w, want);
                // The write is a valid record that wins over the old one.
                let (cur, _) = current(Some(&s.encode()), Some(&w.encode()));
                assert_eq!(cur, w);
            }
            // Never a slot on trial when a write failed.
            if let Target::Slot(t) = on_write_failed(&s) {
                assert!(s.good[t as usize] && !s.bad[t as usize]);
            }
        });
    }

    /// Power cut during a write: whatever the second variable holds (old,
    /// new, torn or gone), the current state is the old one or the new one.
    #[test]
    fn fuzz_torn_write_keeps_old_or_new() {
        fuzzkit::run("bootstate-torn", 0x7044, |rng| {
            let mut old = random_state(rng);
            old.version = rng.below(1000);
            let (cur, var) = current(Some(&old.encode()), None);
            assert_eq!((cur, var), (old, Var::Second));
            let Some(new) = decide(&old).write else {
                return;
            };
            let full = new.encode();
            let cut = rng.below(LEN as u64 + 1) as usize;
            // The firmware may leave the old contents, nothing, or a prefix
            // of the new bytes over the old.
            let prev = State::initial().encode();
            let mut torn = prev;
            torn[..cut].copy_from_slice(&full[..cut]);
            let second: Option<&[u8]> = match rng.below(3) {
                0 => None,
                1 => Some(&torn[..]),
                _ => Some(&full[..]),
            };
            let (got, _) = current(Some(&old.encode()), second);
            assert!(got == old || got == new, "{got:?}");
        });
    }

    /// What the kernel is told, worked by hand from the Slot line each
    /// boot prints (slots-case.sh checks the same pairs on real boots).
    #[test]
    fn booted_hand_worked() {
        let bs = |slot, reason, state_version, tries_left| lp::BootSlot {
            slot,
            reason,
            state_version,
            tries_left,
            ..lp::BootSlot::NONE
        };
        // B on trial, A good, version 4: one try used, version 5 written.
        let old = st(Slot::B, [3, 3], [true, false], [false, false]);
        let d = decide(&State { version: 4, ..old });
        assert_eq!(d.why, Why::Trial);
        let b = booted(
            &State { version: 4, ..old },
            d.target,
            Some(d.why),
            d.write,
            0,
        );
        assert_eq!(b, bs(lp::BOOT_SLOT_B, lp::BOOT_REASON_TRIAL, 5, 2));
        // The same with the write refused: A, the old version and A's tries.
        let t = on_write_failed(&State { version: 4, ..old });
        let b = booted(&State { version: 4, ..old }, t, None, None, 0);
        assert_eq!(b, bs(lp::BOOT_SLOT_A, lp::BOOT_REASON_WRITE_FAILED, 4, 3));
        // A good: nothing written, version 7 stays.
        let good = st(Slot::A, [3, 3], [true, false], [false, false]);
        let d = decide(&good);
        let b = booted(&good, d.target, Some(d.why), d.write, 0);
        assert_eq!(b, bs(lp::BOOT_SLOT_A, lp::BOOT_REASON_GOOD, 7, 3));
        // Both bad: recovery, the copy picked by the loader, no tries.
        let both = st(Slot::A, [3, 3], [true, true], [true, true]);
        let d = decide(&both);
        assert_eq!(d.target, Target::Recovery);
        let r1 = booted(&both, d.target, Some(d.why), d.write, 0);
        let r2 = booted(&both, d.target, Some(d.why), d.write, 1);
        assert_eq!(
            r1,
            bs(lp::BOOT_SLOT_RECOVERY_1, lp::BOOT_REASON_BOTH_FAILED, 7, 0)
        );
        assert_eq!(
            r2,
            bs(lp::BOOT_SLOT_RECOVERY_2, lp::BOOT_REASON_BOTH_FAILED, 7, 0)
        );
        // B out of tries, A good: back on A, version 8, A's tries.
        let out = st(Slot::B, [3, 0], [true, false], [false, false]);
        let d = decide(&out);
        assert_eq!(d.why, Why::Fallback);
        let b = booted(&out, d.target, Some(d.why), d.write, 0);
        assert_eq!(b, bs(lp::BOOT_SLOT_A, lp::BOOT_REASON_FALLBACK, 8, 3));
    }

    #[test]
    fn redirect_hand_worked() {
        // A good, B staged and on trial at version 4, nothing written yet:
        // B uses one of its 3 tries, version 5.
        let old = State {
            version: 4,
            ..st(Slot::A, [3, 3], [true, false], [false, false])
        };
        assert!(countable(&old, Slot::B, true));
        assert!(!countable(&old, Slot::B, false));
        assert!(countable(&old, Slot::A, false));
        let (from, write) = redirect(&old, 4, Slot::B).unwrap();
        let w = write.unwrap();
        assert_eq!((w.version, w.active, w.tries), (5, Slot::B, [3, 2]));
        let b = booted(&from, Target::Slot(Slot::B), Some(Why::Newer), write, 0);
        assert_eq!(
            (b.slot, b.reason, b.state_version, b.tries_left),
            (lp::BOOT_SLOT_B, lp::BOOT_REASON_NEWER, 5, 2)
        );
        // Both on trial, and A's try already written as version 5: version 6
        // gives A its try back and takes one from B.
        let both = State {
            good: [false, false],
            ..old
        };
        let w = redirect(&both, 5, Slot::B).unwrap().1.unwrap();
        assert_eq!((w.version, w.tries), (6, [3, 2]));
        // A pending hibernation image of the refused slot is given up.
        let hib = State {
            hibernate: Some(Slot::A),
            ..old
        };
        let w = redirect(&hib, 4, Slot::B).unwrap().1.unwrap();
        assert_eq!((w.active, w.hibernate), (Slot::B, None));
        // A good target needs no write.
        let good = State {
            good: [true, true],
            ..old
        };
        assert_eq!(redirect(&good, 4, Slot::B).unwrap().1, None);
        // Bad, out of tries, or no version left: B cannot boot.
        let bad = State {
            bad: [false, true],
            ..old
        };
        let spent = State {
            tries: [3, 0],
            ..old
        };
        for s in [bad, spent] {
            assert!(!countable(&s, Slot::B, true));
            assert_eq!(redirect(&s, 4, Slot::B), None);
        }
        assert_eq!(redirect(&old, u64::MAX, Slot::B), None);
    }

    /// A safe-mode boot of a slot on trial leaves everything but the version
    /// as it was before the boot.
    #[test]
    fn give_back_undoes_the_try() {
        // B on its second try: 2 left, 1 after this boot, 2 again.
        let s = st(Slot::B, [3, 2], [true, false], [false, false]);
        let w = decide(&s).write.unwrap();
        assert_eq!((w.version, w.tries), (8, [3, 1]));
        let back = give_back(&w, Slot::B).unwrap();
        assert_eq!((back.version, back.tries), (9, [3, 2]));
        assert!(after_failure(&s, Slot::B, Some(Why::Trial)));
        // The first try of an update is no failure; a fallback is one.
        let first = st(Slot::B, [3, 3], [true, false], [false, false]);
        assert!(!after_failure(&first, Slot::B, Some(Why::Trial)));
        assert!(!after_failure(&first, Slot::A, Some(Why::Good)));
        assert!(after_failure(&first, Slot::A, Some(Why::Fallback)));

        fuzzkit::run("bootstate-give-back", 0x5afe, |r| {
            let s = random_state(r);
            let d = decide(&s);
            let (Target::Slot(slot), Some(w)) = (d.target, d.write) else {
                return;
            };
            let Some(back) = give_back(&w, slot) else {
                assert!(s.good[slot.index()] || w.version == u64::MAX);
                return;
            };
            assert_eq!(back.version, w.version + 1);
            let same = State {
                version: s.version,
                active: s.active,
                ..back
            };
            assert_eq!(same, s);
            assert_eq!(back.active, slot);
        });
    }

    /// `redirect` agrees with `countable`, never touches the flags, and
    /// takes at most one try, only from the slot it boots.
    #[test]
    fn redirect_matches_countable() {
        fuzzkit::run("bootstate-redirect", 0x4ed1, |r| {
            let s = random_state(r);
            let to = if r.below(2) == 0 { Slot::A } else { Slot::B };
            let stored = s.version.saturating_add(r.below(2));
            let got = redirect(&s, stored, to);
            let can = countable(&s, to, stored != u64::MAX);
            if stored != u64::MAX {
                assert_eq!(got.is_some(), can, "{s:?}");
            }
            let Some((from, write)) = got else { return };
            let now = write.unwrap_or(from);
            let (i, o) = (to.index(), to.other().index());
            assert_eq!((now.good, now.bad), (s.good, s.bad));
            assert_eq!((now.active, now.hibernate), (to, None));
            assert_eq!(now.tries[o], s.tries[o]);
            assert_eq!(now.tries[i] + (!s.good[i]) as u8, s.tries[i]);
            assert_eq!(write.is_some(), !s.good[i]);
            assert!(write.is_none_or(|w| w.version == stored + 1));
        });
    }

    /// Every decision gives a response the conformance kernel accepts:
    /// slot and reason in range, NONE never used, recovery with 0 tries.
    #[test]
    fn booted_always_in_range() {
        fuzzkit::run("bootstate-booted", 0xb007, |r| {
            let s = random_state(r);
            let d = decide(&s);
            let copy = r.below(2) as usize;
            for b in [
                booted(&s, d.target, Some(d.why), d.write, copy),
                booted(&s, on_write_failed(&s), None, None, copy),
            ] {
                assert!(
                    (lp::BOOT_SLOT_A..=lp::BOOT_SLOT_RECOVERY_2).contains(&b.slot),
                    "{b:?}"
                );
                assert!(
                    (lp::BOOT_REASON_GOOD..=lp::BOOT_REASON_WRITE_FAILED).contains(&b.reason),
                    "{b:?}"
                );
                assert!(b.slot <= lp::BOOT_SLOT_B || b.tries_left == 0, "{b:?}");
                assert!(b.tries_left <= 3 && b.state_version >= s.version, "{b:?}");
            }
        });
    }
}
