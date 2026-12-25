//! Commits are atomic even when superblock writes fail first.
//!
//! For every set of superblock slots whose writes fail (leaving the slot
//! torn), one commit runs into the failures, the device then recovers, and
//! the next commit is cut at every write point with every write in flight
//! torn. Mount must always find the volume, holding exactly the last
//! commit that completed or the state of the one in progress.

use optimalfs::sim::{CrashDevice, Rng};
use optimalfs::*;

const BLOCKS: u64 = 4096;
const SLOTS: [u64; 4] = [0, 1, BLOCKS - 1, BLOCKS - 2];

fn opts() -> FormatOptions {
    FormatOptions {
        passphrase: None,
        kdf: KdfParams::INSECURE_FAST_FOR_TESTS,
        quarantine_min_ns: 0,
        meta_chunk_blocks: 0,
        intent_log_blocks: None,
    }
}

/// The value every file holds in state `n`.
fn put(fs: &mut Filesystem<CrashDevice>, n: u8) {
    for name in [&b"a"[..], b"b"] {
        let ino = match fs.lookup(ROOT_INO, name) {
            Ok(i) => i,
            Err(_) => fs.create(ROOT_INO, name, 0o644).unwrap(),
        };
        fs.write(ino, 0, &[n; 9000]).unwrap();
    }
}

fn get(fs: &mut Filesystem<CrashDevice>) -> Result<u8> {
    let mut seen = None;
    for name in [&b"a"[..], b"b"] {
        let ino = fs.lookup(ROOT_INO, name)?;
        let mut buf = [0u8; 9000];
        assert_eq!(fs.read(ino, 0, &mut buf)?, 9000);
        assert!(buf.iter().all(|&x| x == *seen.get_or_insert(buf[0])));
    }
    Ok(seen.unwrap())
}

/// What goes wrong while state 2 commits.
#[derive(Debug, Clone, Copy)]
enum Fault {
    /// Writes to these superblock slots (bit per slot) fail, leaving the
    /// slot torn.
    Slots(u8),
    /// The commit's flush with this index fails, once, and drops what the
    /// device had cached. Writes to the slots fail too.
    Flush(u64, u8),
    /// The commit's flush with this index fails, once, but the writes it
    /// covered land all the same. Power goes after this many more write
    /// points.
    FlushThenCut(u64, u64),
}

/// Commits state 1, writes state 2 (and with `synced` makes it durable
/// with fsync), then tries to commit it while `fault` happens. Returns the
/// volume and whether that commit completed.
fn failing(parity: u64, synced: bool, fault: Fault) -> (Filesystem<CrashDevice>, bool) {
    let mut fs = Filesystem::format(
        CrashDevice::new(BLOCKS, 9),
        &opts(),
        &mut Rng::new(1),
        Box::new(ZeroClock),
    )
    .unwrap();
    for _ in 0..=parity {
        put(&mut fs, 1);
        fs.commit().unwrap();
    }
    put(&mut fs, 2);
    if synced {
        let g = fs.generation();
        for name in [&b"a"[..], b"b"] {
            let ino = fs.lookup(ROOT_INO, name).unwrap();
            fs.fsync(ino).unwrap();
        }
        assert_eq!(fs.generation(), g, "fsync went to the intent log");
    }
    let d = fs.device_mut();
    d.faults.failed_writes_tear = true;
    let slots = match fault {
        Fault::Slots(m) => m,
        Fault::Flush(at, m) => {
            d.faults.fail_flush_at = Some(d.flushes + at);
            d.faults.failed_flush_loses_cache = true;
            m
        }
        Fault::FlushThenCut(at, cut) => {
            d.faults.fail_flush_at = Some(d.flushes + at);
            d.cut_at = Some(d.write_points() + cut);
            0
        }
    };
    for (s, addr) in SLOTS.into_iter().enumerate() {
        if slots & 1 << s != 0 {
            d.faults.bad_blocks.insert(addr);
        }
    }
    let done = fs.commit().is_ok();
    let d = fs.device_mut();
    d.faults.bad_blocks.clear();
    d.faults.fail_flush_at = None;
    (fs, done)
}

/// Cuts the commit after `failing(parity, synced, fault)` at every write
/// point. Adds the cuts that lost something to `lost`; returns the count.
fn cut_everywhere(parity: u64, synced: bool, fault: Fault, lost: &mut Vec<String>) -> u32 {
    for cut in 0.. {
        let (mut fs, done) = failing(parity, synced, fault);
        // A degraded volume takes no new changes: its next commit carries
        // the ones the failed commit left in memory.
        let (last, next) = if done { (2, 3) } else { (1, 2) };
        if done {
            // A commit that completed on one slot only leaves the volume
            // unable to commit again if the others are still dead.
            put(&mut fs, next);
        }
        // What fsync promised holds whether or not the commit completed.
        let last = if synced { 2 } else { last };
        let at = fs.device().write_points() + u64::from(cut);
        fs.device_mut().cut_at = Some(at);
        let mut r = fs.commit();
        if r == Err(Error::DeviceFailing) {
            r = fs.commit();
        }
        let finished = r.is_ok();
        let mut dev = fs.into_device();
        let powered = dev.powered();
        let img = dev.crash_image_tearing(&SLOTS);
        let what = format!("parity {parity} synced {synced} {fault:?} cut {cut}");
        match Filesystem::mount(
            CrashDevice::from_image(img, 3),
            &MountOptions::default(),
            &mut Rng::new(4),
            Box::new(ZeroClock),
        ) {
            Ok(mut fs) => match get(&mut fs) {
                Ok(v) if v == next || (!finished && v == last) => {}
                v => lost.push(format!("{what}: state {v:?}")),
            },
            Err(e) => lost.push(format!("{what}: {e:?}")),
        }
        if powered {
            // Poisoned: the failed flush dropped file data the commit
            // needed, so the volume wants a remount.
            assert!(finished || r == Err(Error::Poisoned), "{what}: {r:?}");
            return cut + 1;
        }
    }
    unreachable!()
}

#[test]
fn a_commit_after_failed_superblock_writes_can_be_cut_anywhere() {
    let (mut cuts, mut lost) = (0, Vec::new());
    for parity in 0..2 {
        for synced in [false, true] {
            for slots in 0..16u8 {
                cuts += cut_everywhere(parity, synced, Fault::Slots(slots), &mut lost);
            }
        }
    }
    eprintln!("{cuts} cuts");
    assert!(lost.is_empty(), "{} lost: {lost:#?}", lost.len());
}

#[test]
fn a_commit_after_a_failed_flush_can_be_cut_anywhere() {
    let (mut cuts, mut lost) = (0, Vec::new());
    for parity in 0..2 {
        for synced in [false, true] {
            for slots in [0, 0b0001, 0b0010, 0b0100, 0b1000, 0b0011, 0b1010] {
                for flush in 0..5 {
                    let fault = Fault::Flush(flush, slots);
                    cuts += cut_everywhere(parity, synced, fault, &mut lost);
                }
            }
        }
    }
    eprintln!("{cuts} cuts");
    assert!(lost.is_empty(), "{} lost: {lost:#?}", lost.len());
}

/// Mounts what `failing(parity, true, fault)` left after a power cut, and
/// commits state 3, cutting that at every write point. Adds the cuts that
/// lost something to `lost`; returns the count.
fn cut_next_mount(parity: u64, fault: Fault, seed: u64, lost: &mut Vec<String>) -> u32 {
    let (fs, _) = failing(parity, true, fault);
    let start = fs.into_device().crash_image();
    for cut in 0.. {
        let mut dev = CrashDevice::from_image(start.clone(), seed);
        dev.cut_at = Some(cut.into());
        let r = Filesystem::mount(
            &mut dev,
            &MountOptions::default(),
            &mut Rng::new(5),
            Box::new(ZeroClock),
        )
        .and_then(|mut fs| {
            for name in [&b"a"[..], b"b"] {
                let ino = fs.lookup(ROOT_INO, name)?;
                fs.write(ino, 0, &[3; 9000])?;
            }
            fs.commit()
        });
        let powered = dev.powered();
        let img = dev.crash_image_tearing(&SLOTS);
        let v = Filesystem::mount(
            CrashDevice::from_image(img, 3),
            &MountOptions::default(),
            &mut Rng::new(4),
            Box::new(ZeroClock),
        )
        .and_then(|mut fs| get(&mut fs));
        if v != Ok(3) && (r.is_ok() || v != Ok(2)) {
            lost.push(format!(
                "parity {parity} {fault:?} seed {seed} cut {cut}: {v:?}"
            ));
        }
        if powered {
            assert_eq!(r, Ok(()));
            return cut + 1;
        }
    }
    unreachable!()
}

/// A failed commit, a power cut, then the next mount and its first commit
/// cut at every write point. What fsync promised must come through both:
/// a slot holding a failed attempt must not be taken for a copy of the
/// commit that has the intent log.
#[test]
fn the_mount_after_a_failed_commit_can_be_cut_anywhere() {
    let (mut cuts, mut lost) = (0, Vec::new());
    for parity in 0..2 {
        for slots in 0..16u8 {
            cuts += cut_next_mount(parity, Fault::Slots(slots), 1, &mut lost);
        }
        for flush in 0..4 {
            for cut in 0..16 {
                let fault = Fault::FlushThenCut(flush, cut);
                cuts += cut_next_mount(parity, fault, 1, &mut lost);
            }
        }
    }
    eprintln!("{cuts} cuts");
    assert!(lost.is_empty(), "{} lost: {lost:#?}", lost.len());
}

const FILES: usize = 400;
/// The unmounted transaction changes one file in this many.
const STEP: usize = 20;

/// A volume whose tree has several levels, holding state 1.
fn big_image(parity: u64) -> Vec<u8> {
    let mut fs = Filesystem::format(
        CrashDevice::new(BLOCKS, 9),
        &opts(),
        &mut Rng::new(1),
        Box::new(ZeroClock),
    )
    .unwrap();
    for i in 0..FILES {
        let ino = fs
            .create(ROOT_INO, format!("file{i}").as_bytes(), 0o644)
            .unwrap();
        fs.write(ino, 0, &[1; 100]).unwrap();
    }
    for n in 0..=parity {
        fs.create(ROOT_INO, format!("extra{n}").as_bytes(), 0o644)
            .unwrap();
        fs.commit().unwrap();
    }
    let mut dev = fs.into_device();
    dev.flush().unwrap();
    dev.crash_image()
}

/// An unmount that meets a failing superblock write, cut at every write
/// point: whatever mount finds must be whole. A copy that says "cleanly
/// unmounted" is mounted without the recovery check, so none may ever be
/// left behind by an attempt whose blocks were then reused.
#[test]
fn an_unmount_after_a_failed_superblock_write_can_be_cut_anywhere() {
    let (mut cuts, mut lost) = (0, Vec::new());
    for parity in 0..2 {
        let start = big_image(parity);
        for bad in SLOTS {
            for cut in 0.. {
                let mut finished = false;
                for seed in 0..4 {
                    let mut dev = CrashDevice::from_image(start.clone(), seed);
                    let mut fs = Filesystem::mount(
                        &mut dev,
                        &MountOptions::default(),
                        &mut Rng::new(2),
                        Box::new(ZeroClock),
                    )
                    .unwrap();
                    // Few enough files that no commit runs before the unmount.
                    for i in (0..FILES).step_by(STEP) {
                        let ino = fs.lookup(ROOT_INO, format!("file{i}").as_bytes()).unwrap();
                        fs.write(ino, 0, &[2; 100]).unwrap();
                    }
                    let d = fs.device_mut();
                    d.faults.failed_writes_tear = true;
                    d.faults.bad_blocks.insert(bad);
                    d.cut_at = Some(d.write_points() + cut);
                    let done = fs.unmount().is_ok();
                    finished = dev.powered();
                    let img = dev.crash_image();
                    let what = format!("parity {parity} bad {bad} cut {cut} seed {seed}");
                    let r = Filesystem::mount(
                        CrashDevice::from_image(img, 3),
                        &MountOptions::default(),
                        &mut Rng::new(4),
                        Box::new(ZeroClock),
                    )
                    .and_then(|mut fs| {
                        let mut sum = 0usize;
                        for i in 0..FILES {
                            let ino = fs.lookup(ROOT_INO, format!("file{i}").as_bytes())?;
                            let mut b = [0u8; 100];
                            fs.read(ino, 0, &mut b)?;
                            sum += b[0] as usize;
                        }
                        let r = fsck::check(&mut fs, true)?;
                        Ok((sum, r.errors))
                    });
                    match r {
                        Ok((s, e))
                            if e.is_empty()
                                && (s == FILES + FILES / STEP || (s == FILES && !done)) => {}
                        r => lost.push(format!("{what}: {r:?}")),
                    }
                    cuts += 1;
                }
                if finished {
                    break;
                }
            }
        }
    }
    eprintln!("{cuts} cuts");
    assert!(lost.is_empty(), "{} lost: {lost:#?}", lost.len());
}
