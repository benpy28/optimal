//! Changing key slots: once a call returns `Ok`, no superblock copy may
//! still open with a passphrase it replaced or removed.

use crate::crypto::KdfParams;
use crate::device::IoError;
use crate::error::Error;
use crate::fs::{Filesystem, FormatOptions, MountOptions, ROOT_INO, ZeroClock};
use crate::sim::{CrashDevice, Rng};
use crate::superblock::{candidates, slot_addr};
use alloc::boxed::Box;
use alloc::vec::Vec;

const TOTAL: u64 = 4096;

/// An encrypted volume with passphrase "old" in key slot 0 and "other" in
/// key slot 1, `extra` commits later (so both slot parities get tested).
fn fresh(extra: u64) -> Filesystem<CrashDevice> {
    let mut fs = Filesystem::format(
        CrashDevice::new(TOTAL, 9),
        &FormatOptions {
            passphrase: Some(b"old".to_vec()),
            kdf: KdfParams::INSECURE_FAST_FOR_TESTS,
            quarantine_min_ns: 0,
            meta_chunk_blocks: 0,
            intent_log_blocks: None,
        },
        &mut Rng::new(1),
        Box::new(ZeroClock),
    )
    .unwrap();
    fs.set_passphrase(1, b"old", b"other", &mut Rng::new(2))
        .unwrap();
    for i in 0..extra {
        fs.create(ROOT_INO, &[b'a' + i as u8], 0o644).unwrap();
        fs.commit().unwrap();
    }
    fs
}

/// The superblock slots on the device whose copy opens with `pass`.
fn opens(fs: &mut Filesystem<CrashDevice>, pass: &[u8]) -> Vec<u32> {
    let mut v: Vec<u32> = candidates(fs.device_mut())
        .unwrap()
        .iter()
        .filter(|c| c.header.unlock(pass).is_ok())
        .map(|c| c.header.slot)
        .collect();
    v.sort();
    v
}

/// The two ways to retire "old", leaving "other" valid.
fn retire(fs: &mut Filesystem<CrashDevice>, replace: bool) -> crate::Result<()> {
    if replace {
        fs.set_passphrase(0, b"other", b"new", &mut Rng::new(3))
    } else {
        fs.remove_keyslot(0)
    }
}

#[test]
fn a_retired_passphrase_opens_no_superblock() {
    for extra in 0..2 {
        for replace in [false, true] {
            let mut fs = fresh(extra);
            assert_eq!(opens(&mut fs, b"old").len(), 4);
            retire(&mut fs, replace).unwrap();
            assert_eq!(opens(&mut fs, b"old"), []);
            assert_eq!(opens(&mut fs, b"other"), [0, 1, 2, 3]);
            assert_eq!(opens(&mut fs, b"new").len(), 4 * replace as usize);
        }
    }
}

/// One write or flush of the call fails (a flush dropping what it was to
/// make durable), at every point in turn: `Ok`
/// still means retired everywhere, and nothing locks "other" out.
#[test]
fn a_single_failure_never_leaves_the_old_passphrase_behind_an_ok() {
    for replace in [false, true] {
        for flush in [false, true] {
            for n in 0.. {
                let mut fs = fresh(1);
                let d = fs.device_mut();
                let at = n + if flush { d.flushes } else { d.writes };
                if flush {
                    d.faults.fail_flush_at = Some(at);
                    d.faults.failed_flush_loses_cache = true;
                } else {
                    d.faults.fail_write_at = Some(at);
                }
                let r = retire(&mut fs, replace);
                let d = fs.device_mut();
                let hit = at < if flush { d.flushes } else { d.writes };
                let old = opens(&mut fs, b"old");
                // Only a superblock write that fails may cost an `Ok`.
                assert!(old.is_empty() || r == Err(Error::DeviceFailing), "{n}");
                assert!(!flush || r == Ok(()), "flush {n}: {r:?}");
                assert!(!opens(&mut fs, b"other").is_empty());
                // The device works again: asking once more finishes it.
                if r.is_err() {
                    fs.set_passphrase(0, b"other", b"new", &mut Rng::new(4))
                        .unwrap();
                    assert_eq!(opens(&mut fs, b"old"), []);
                }
                if !hit {
                    assert!(n >= if flush { 3 } else { 6 });
                    break;
                }
            }
        }
    }
}

/// A slot that no longer takes writes keeps the old copy: the call says
/// so, though the change holds everywhere else. Adding a passphrase to an
/// empty key slot retires nothing, so there it is no error.
#[test]
fn a_dead_slot_that_keeps_the_old_passphrase_is_an_error() {
    for slot in 0..4u32 {
        let mut fs = fresh(1);
        let bad = slot_addr(slot, TOTAL);
        fs.device_mut().faults.bad_blocks.insert(bad);
        fs.set_passphrase(2, b"old", b"added", &mut Rng::new(5))
            .unwrap();
        assert_eq!(opens(&mut fs, b"added").len(), 3);
        assert_eq!(fs.remove_keyslot(0), Err(Error::DeviceFailing));
        assert_eq!(opens(&mut fs, b"old"), [slot]);
        assert!(!fs.degraded(), "the volume still takes changes");
    }
}

/// Three slots die at once. If the change landed on the fourth (it does
/// for some slots; for others the attempts run out first) the next commit
/// is refused, but the change is not undone: the first commit once the
/// device works again finishes it. If it did not land, it is undone.
#[test]
fn a_key_change_that_landed_once_is_kept() {
    let mut landed = 0;
    for alone in 0..4u32 {
        let mut fs = fresh(0);
        for slot in (0..4).filter(|&s| s != alone) {
            let bad = slot_addr(slot, TOTAL);
            fs.device_mut().faults.bad_blocks.insert(bad);
        }
        let g = fs.generation();
        assert!(fs.remove_keyslot(0).is_err());
        let kept = fs.generation() > g;
        assert_eq!(opens(&mut fs, b"old").contains(&alone), !kept);
        fs.device_mut().faults.bad_blocks.clear();
        fs.commit().unwrap();
        assert_eq!(opens(&mut fs, b"old").is_empty(), kept);
        landed += kept as u32;
    }
    assert!((1..4).contains(&landed), "{landed}");
}

/// Nothing could be written: the key slots stay as they were, in memory
/// too, so a later commit does not apply a change that was refused.
#[test]
fn a_key_change_that_did_not_commit_is_undone() {
    for replace in [false, true] {
        let mut fs = fresh(0);
        fs.device_mut().faults.all_writes_fail = true;
        assert_eq!(retire(&mut fs, replace), Err(Error::Io(IoError::Failed)));
        fs.device_mut().faults.all_writes_fail = false;
        fs.commit().unwrap();
        assert_eq!(opens(&mut fs, b"old"), [0, 1, 2, 3]);
        assert_eq!(opens(&mut fs, b"new"), []);
        let dev = fs.into_device();
        Filesystem::mount(
            dev,
            &MountOptions {
                passphrase: Some(b"old".to_vec()),
                ..Default::default()
            },
            &mut Rng::new(6),
            Box::new(ZeroClock),
        )
        .unwrap();
    }
}
