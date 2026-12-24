//! Read-around for tree nodes (`src/readahead.rs`): it must cut the number
//! of device requests on cold walks, stay cheap when it does not help, and
//! never change a result, whatever the extra blocks hold.

use optimalfs::sim::Rng;
use optimalfs::*;
use std::collections::BTreeSet;

const BS: usize = BLOCK_SIZE;
const FILES: u64 = 20_000;

/// A device that can refuse some reads, and remembers how many.
struct Picky {
    dev: MemDevice,
    /// Reads of more than one block fail while set.
    single_only: bool,
    refused: u64,
}

impl BlockDevice for Picky {
    fn num_blocks(&self) -> u64 {
        self.dev.num_blocks()
    }
    fn read(&mut self, block: u64, buf: &mut [u8]) -> std::result::Result<(), IoError> {
        if self.single_only && buf.len() > BS {
            self.refused += 1;
            return Err(IoError::Failed);
        }
        self.dev.read(block, buf)
    }
    fn write(&mut self, block: u64, buf: &[u8]) -> std::result::Result<(), IoError> {
        self.dev.write(block, buf)
    }
    fn flush(&mut self) -> std::result::Result<(), IoError> {
        self.dev.flush()
    }
}

fn pass(enc: bool) -> Option<Vec<u8>> {
    enc.then(|| b"pw".to_vec())
}

fn mount(img: Vec<u8>, enc: bool, cache_nodes: usize) -> Filesystem<Picky> {
    let opts = MountOptions {
        passphrase: pass(enc),
        cache_nodes,
        ..MountOptions::default()
    };
    let dev = Picky {
        dev: MemDevice::from_image(img),
        single_only: false,
        refused: 0,
    };
    Filesystem::mount(dev, &opts, &mut Rng::new(2), Box::new(ZeroClock)).unwrap()
}

/// A cleanly unmounted volume with [`FILES`] empty files in one directory,
/// committed every `every` creates, and the directory's inode number.
fn volume(enc: bool, every: u64) -> (Vec<u8>, u64) {
    let opts = FormatOptions {
        passphrase: pass(enc),
        kdf: KdfParams::INSECURE_FAST_FOR_TESTS,
        quarantine_min_ns: 0,
        meta_chunk_blocks: 0,
        intent_log_blocks: Some(0),
    };
    let dev = MemDevice::new(40_000);
    let mut fs = Filesystem::format(dev, &opts, &mut Rng::new(1), Box::new(ZeroClock)).unwrap();
    let d = fs.mkdir(ROOT_INO, b"many", 0o755).unwrap();
    for i in 0..FILES {
        fs.create(d, &name(i), (i % 0o1000) as u32).unwrap();
        if i % every == every - 1 {
            fs.commit().unwrap();
        }
    }
    (fs.unmount().unwrap().into_image(), d)
}

fn name(i: u64) -> Vec<u8> {
    format!("file-{i:06}").into_bytes()
}

/// Looks up and stats file `i`, checking the answer.
fn stat<D: BlockDevice>(fs: &mut Filesystem<D>, d: u64, i: u64) {
    let ino = fs.lookup(d, &name(i)).unwrap();
    let a = fs.getattr(ino).unwrap();
    assert_eq!((a.ino, a.perm), (ino, (i % 0o1000) as u32), "file {i}");
}

#[test]
fn cold_stats_need_few_requests() {
    // Without read-around every tree node is one request, so the number of
    // nodes the walk needs is the number of requests it used to make.
    // Commits every 1,000 creates scatter the leaves, one commit packs them.
    for (enc, every, at_least) in [(false, FILES, 5), (true, FILES, 5), (false, 1000, 3)] {
        let (img, d) = volume(enc, every);
        let mut fs = mount(img, enc, 8192);
        let before = fs.io_stats();
        for i in 0..FILES {
            stat(&mut fs, d, i);
        }
        let s = fs.io_stats();
        let requests = s.read_requests - before.read_requests;
        let blocks = s.blocks_read - before.blocks_read;
        // Nodes used: those requested on their own account, plus those
        // read ahead and used.
        let nodes = requests + s.nodes_ahead_used - before.nodes_ahead_used;
        println!("enc {enc} every {every}: {nodes} nodes, {requests} requests, {blocks} blocks");
        assert!(
            nodes >= 1000,
            "{nodes} nodes: too small a tree to say anything"
        );
        assert!(
            requests * at_least <= nodes,
            "enc {enc} every {every}: {requests} requests for {nodes} nodes"
        );
        assert!(
            blocks <= nodes * 2,
            "{blocks} blocks read for {nodes} nodes"
        );
        // A warm walk reads nothing.
        for i in 0..FILES {
            stat(&mut fs, d, i);
        }
        assert_eq!(fs.io_stats().read_requests, s.read_requests);
    }
}

#[test]
fn window_closes_when_neighbours_go_unused() {
    // Random stats with room for only a sliver of the tree in memory:
    // nearly every neighbour is dropped before anyone asks for it. The
    // window must close, so that over a long run the extra blocks stay a
    // small part of what is read.
    let (img, d) = volume(false, FILES);
    let mut fs = mount(img, false, 64);
    let mut r = Rng::new(3);
    for _ in 0..2000 {
        stat(&mut fs, d, r.below(FILES));
    }
    let a = fs.io_stats();
    for _ in 0..20_000 {
        stat(&mut fs, d, r.below(FILES));
    }
    let b = fs.io_stats();
    let requests = b.read_requests - a.read_requests;
    let blocks = b.blocks_read - a.blocks_read;
    println!("{requests} requests, {blocks} blocks");
    assert!(requests > 20_000, "{requests}: the cache held the tree");
    assert!(
        blocks <= requests * 3 / 2,
        "{blocks} blocks for {requests} requests"
    );
}

/// Physical copies 0 and 1 of every used metadata block.
fn meta_blocks(fs: &mut Filesystem<Picky>) -> Vec<(u64, u64)> {
    let mut out = Vec::new();
    for (id, e) in fs.metadata_chunks().unwrap() {
        for off in (0..e.len as u64).filter(|&o| e.is_used(o)) {
            let l = fs.metadata_address(id, off);
            out.push(fs.resolve_metadata(l).unwrap());
        }
    }
    out
}

#[test]
fn damaged_neighbours_are_found_and_repaired_like_any_other() {
    for enc in [false, true] {
        let (img, d) = volume(enc, FILES);
        let mut fs = mount(img, enc, 8192);
        let blocks = meta_blocks(&mut fs);
        // Every third block loses copy 0 after the mount, so nothing but
        // the walk itself can notice.
        let mut r = Rng::new(7);
        let mut bad = BTreeSet::new();
        for &(p0, _) in blocks.iter().step_by(3) {
            let at = p0 as usize * BS + r.below(BS as u64) as usize;
            fs.device_mut().dev.image_mut()[at] ^= 1 << r.below(8);
            bad.insert(p0);
        }
        fs.drop_caches();
        for i in 0..FILES {
            stat(&mut fs, d, i);
        }
        let s = fs.io_stats();
        // A walk over all names and inodes visits every tree node, and
        // each damaged one is counted exactly once. What it doesn't visit
        // (space map, free log, root block) is a handful of blocks.
        assert!(
            s.bad_copies <= bad.len() as u64 && s.bad_copies + 10 >= bad.len() as u64,
            "enc {enc}: {} of {} damaged copies seen",
            s.bad_copies,
            bad.len()
        );
        assert!(s.nodes_ahead_used > 0);
        fs.commit().unwrap();
        assert_eq!(fs.io_stats().copies_repaired, s.bad_copies);
        fsck::scrub_metadata(&mut fs).unwrap();
        fs.commit().unwrap();
        let rep = fsck::check(&mut fs, true).unwrap();
        assert!(rep.ok() && rep.bad_copies == 0, "{:?}", rep.errors);
        fs.drop_caches();
        for i in 0..FILES {
            stat(&mut fs, d, i);
        }
    }
}

#[test]
fn a_lost_neighbour_fails_only_its_own_reads() {
    // Both copies of one tree node are gone. Files on other nodes, read in
    // the same requests, must not notice; files on it must fail, not lie.
    let (img, d) = volume(false, FILES);
    let mut fs = mount(img, false, 8192);
    let (p0, p1) = {
        let b = meta_blocks(&mut fs);
        // Leaves far outnumber everything else; the walk below checks the
        // choice did hit one.
        b[b.len() / 2]
    };
    for p in [p0, p1] {
        fs.device_mut().dev.image_mut()[p as usize * BS + 100] ^= 0x10;
    }
    fs.drop_caches();
    let mut failed = 0;
    for i in 0..FILES {
        let r = fs.lookup(d, &name(i)).and_then(|ino| fs.getattr(ino));
        match r {
            Ok(a) => assert_eq!(a.perm, (i % 0o1000) as u32),
            Err(Error::Corrupt(..)) => failed += 1,
            Err(e) => panic!("file {i}: {e:?}"),
        }
    }
    // One 4 KiB leaf holds at most 4080 / (19 + 12) directory entries.
    assert!((1..=132).contains(&failed), "{failed} files failed");
}

#[test]
fn a_device_that_refuses_long_reads_still_works() {
    let (img, d) = volume(false, FILES);
    let mut fs = mount(img, false, 8192);
    fs.device_mut().single_only = true;
    for i in 0..FILES {
        stat(&mut fs, d, i);
    }
    let refused = fs.device().refused;
    let reads = fs.io_stats().read_requests;
    println!("{refused} of {reads} reads refused");
    // Each refusal closes the window until the next probe, 256 misses on.
    assert!(refused >= 1 && refused <= 1 + reads / 256, "{refused}");
    assert_eq!(fs.io_stats().bad_copies, 0);
    // The device recovers: read-around comes back.
    fs.device_mut().single_only = false;
    fs.drop_caches();
    let used = fs.io_stats().nodes_ahead_used;
    for i in 0..FILES {
        stat(&mut fs, d, i);
    }
    assert!(fs.io_stats().nodes_ahead_used > used);
}

#[test]
fn dropping_caches_drops_what_was_read_ahead() {
    // After the drop every node must come from the device again. All copy 0s
    // are damaged at that point, so a node served from memory shows up as
    // a missing report.
    let (img, d) = volume(false, FILES);
    let mut fs = mount(img, false, 8192);
    let blocks = meta_blocks(&mut fs);
    for i in 0..50 {
        stat(&mut fs, d, i);
    }
    let s = fs.io_stats();
    assert!(s.nodes_ahead - s.nodes_ahead_used > 50, "{s:?}");
    for &(p0, _) in &blocks {
        fs.device_mut().dev.image_mut()[p0 as usize * BS + 7] ^= 1;
    }
    fs.drop_caches();
    for i in 0..FILES {
        stat(&mut fs, d, i);
    }
    let bad = fs.io_stats().bad_copies;
    assert!(bad + 10 >= blocks.len() as u64, "{bad} of {}", blocks.len());
}

#[test]
fn scattered_leaves_still_save_requests_without_much_waste() {
    // Tiny commits scatter a parent's leaves across their chunks, so much
    // of a span is blocks that belong to nobody here.
    let (img, d) = volume(false, 100);
    let mut fs = mount(img, false, 8192);
    let a = fs.io_stats();
    assert_eq!(fs.readdir(d).unwrap().len(), FILES as usize);
    let b = fs.io_stats();
    let requests = b.read_requests - a.read_requests;
    let used = requests + b.nodes_ahead_used - a.nodes_ahead_used;
    let blocks = b.blocks_read - a.blocks_read;
    println!("{used} nodes, {requests} requests, {blocks} blocks");
    assert!(used > 200, "{used} nodes: too small a tree to say anything");
    assert!(
        requests * 5 <= used * 4,
        "{requests} requests, {used} nodes"
    );
    assert!(blocks <= used * 2, "{blocks} blocks, {used} nodes");
}
