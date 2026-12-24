# OptimalFS against ext4: interim results

These are interim numbers from the host-side harness in `fs/bench`. They
are not the Phase 4a storage set in `design/benchmarks.md`. That set runs
the same static binary on Optimal's kernel and on Linux, on reference
machines, and has a 10% gate. Until the kernel has a VFS, these numbers
compare the OptimalFS *library* with ext4 *in the Linux kernel*, on the
same disk. They show where the design stands and where it loses. They are
not a claim about the finished system.

Run: `fs-bench` workflow run 46842959240 on PR 44 (2 Dec 2026), at commit
28a7f7c: main with the intent log, plus the harness. Raw lines are in the
run's `bench-*` artifacts and the table in its `bench-summary` artifact.

## Hardware and storage stack

- **Runners.** GitHub `ubuntu-24.04`, 4 vCPU, about 16 GB RAM, Linux 7.0.
  Each job lands on one of two machine types. Of the 6 jobs here, 3 ran on
  AMD EPYC 7763 (Azure, NVMe) and 3 on Intel Xeon 6975P-C (AWS, root on a
  dm snapshot over EBS and instance storage). Both file systems in a run
  share the VM, so the per-run ratio compares like with like. Absolute
  numbers mix the two machine types, which is why some ranges are wide.
- **Device.** A 17 GiB fully allocated file on the root file system,
  behind a loop device with `--direct-io=on` (the runners have no free
  disk). Both file systems use its first 16 GiB.
- **Flush cost is missing.** The runners mount their root file system
  `nobarrier`. A flush on the loop device reaches the host file system, but
  not a drive cache. **The latencies below therefore do not include the
  cost of a device cache flush**, which on a drive with a volatile write
  cache can be a large part of an fsync. Flush *counts* are
  real and are reported, because they are the part that will carry over.
  Numbers that include flush cost need a reference machine with a real
  drive.

## Baselines

- **ext4.** e2fsprogs 1.47.0 with Ubuntu's `mke2fs.conf` defaults
  (`has_journal extent 64bit flex_bg metadata_csum dir_index ...`, 4 KiB
  blocks), plus `-E nodiscard,lazy_itable_init=0,lazy_journal_init=0`.
  OptimalFS issues no discard, and lazy init would write from a background
  thread during the runs. Default mount options (`rw,relatime`, so
  `data=ordered`, barriers on, `commit=5`). Linux writeback defaults:
  `dirty_ratio` 20, `dirty_background_ratio` 10.
- **ext4, encrypted.** The same, on dm-crypt LUKS2 with cryptsetup 2.7.0's
  defaults: `aes-xts-plain64`, 512-bit key, with `--sector-size 4096`.
- **OptimalFS, plain.** Default `FormatOptions` and `MountOptions`
  (64 MiB dirty limit, 8,192 cached tree nodes, intent-log ring sized
  automatically: 16,384 blocks here). Every block carries a keyed BLAKE3
  MAC, so this is not "no integrity". ext4 checksums metadata only.
- **OptimalFS, encrypted.** XChaCha20-Poly1305 on every block, a software
  implementation (ext4 here gets AES-NI). The KDF is set to its enforced
  floor (64 MiB, 4 passes). It runs only at format and mount, never inside
  a timed section.

## Method

- **Same operations on both.** One binary (`fs/bench`) runs the workload
  code against a `Target` trait. OptimalFS is called in-process on the raw
  loop device with `O_DIRECT`, and `flush` is `fdatasync` on the block
  device. ext4 is reached through ordinary system calls. **This favours
  OptimalFS on CPU-bound metadata work**: it pays no system call, VFS or
  page-cache cost. Device bytes and flush counts are not affected by this
  and are the most robust comparison.
- **Single-threaded OptimalFS.** Its API is `&mut self` today. Work that
  the kernel would do on other threads (the periodic commit, early
  writeback past the dirty limit) runs inline. The periodic commit runs
  every 5 s, to match ext4's `commit=5`. It runs between operations and is
  counted and timed on its own. It is outside every per-operation latency,
  but inside every total. ext4 does the same work in its own kernel threads.
- **Order.** In each run, the workloads run in a fixed order. Within each
  workload, the two targets alternate which goes first (by run and
  workload). Each target gets a fresh file system for each workload.
  Caches are dropped before each run. A cache drop inside a workload is an
  unmount and mount on both sides. On ext4, `drop_caches` alone was not
  enough: metadata the journal still held stayed in memory, and a "cold"
  stat of 100,000 files read 8 KiB from disk.
- **Counters.** Device bytes, requests and flushes come from
  `/sys/block/<loop>/stat`, the same source for both. The "work" phase
  covers the whole workload plus a final `syncfs`, so ext4 pays for its
  deferred writeback and checkpoints too. OptimalFS also counts what it
  issued. The two agree within 0.04% on every OptimalFS run.
- **Repeats and variance.** 5 runs on each of 3 VMs, per mode, giving 15
  paired runs. Each cell is the median over the 15 runs, with the lowest
  and highest run in brackets. Latency percentiles are nearest-rank within
  a run. The ratio column is the median of the 15 per-run OptimalFS/ext4
  ratios, with their range. Below 1 means OptimalFS took less (time,
  bytes, flushes); for rows marked "rate", above 1 is better for
  OptimalFS.

## Workloads

| Name | What it does |
|---|---|
| page-rewrite | Rewrites the same 4 KiB of a 4 KiB file, then fsyncs, 2,000 times. Latency is the write plus the fsync. This is the SQLite-WAL-tail pattern, and also "fsync latency alone". |
| fsync-bg | 1,000 iterations. Each one appends 2 MiB to a background file without fsync, then rewrites a 4 KiB file and fsyncs it. 2 GiB in all, past Linux's background-writeback threshold. Latency is the 4 KiB write plus its fsync. |
| fsync-burst | 5 bursts. Each burst creates 1,000 new files in a new directory, writes 4 KiB to each and fsyncs it. Latency is the fsync alone. |
| dpkg | 10,000 iterations of: create a 4 KiB file, fsync it, rename it over one of 100 targets, fsync the directory. |
| syncfs-1g | Writes 1 GiB in 1 MiB writes, then calls `syncfs`. Both phases are timed. |
| rand-4k | Fills a 256 MiB file and makes it durable, then drops caches. Then 20,000 random 4 KiB reads; 20,000 random 4 KiB overwrites and one fsync; a cache drop; and 20,000 random reads again. The offsets come from a fixed seed. |
| meta | Creates 100,000 empty files in one directory, then `syncfs`. Then a cache drop, a stat of each file, and an unlink of each followed by `syncfs`. |

## Results (OptimalFS / ext4: median of paired ratios [range], 15 runs)

| Workload, metric | plain | encrypted |
|---|---|---|
| page-rewrite: latency P50 | 2.09 [0.49-4.71] | 0.90 [0.54-1.34] |
| page-rewrite: latency P99 | 0.57 [0.45-0.85] | 0.50 [0.31-0.64] |
| page-rewrite: latency P99.9 | 0.96 [0.61-2.83] | 0.55 [0.41-1.14] |
| page-rewrite: device bytes | 1.12 [0.71-1.66] | 1.43 [1.03-1.53] |
| page-rewrite: device flushes | 0.79 [0.62-0.94] | 0.79 [0.61-0.83] |
| fsync-bg: fsync P50 | 0.42 [0.34-0.50] | 0.47 [0.38-0.59] |
| fsync-bg: fsync P99 | 0.078 [0.004-0.15] | 0.076 [0.011-1.45] |
| fsync-bg: fsync P99.9 | 0.015 [0.003-0.28] | 0.003 [0.001-0.13] |
| fsync-bg: whole loop, stream writes included | 2.43 [2.00-4.89] | 3.13 [2.18-3.34] |
| fsync-burst: fsync P50 | 0.43 [0.39-0.46] | 0.24 [0.18-0.32] |
| fsync-burst: fsync P99.9 | 0.60 [0.40-0.95] | 0.46 [0.25-0.79] |
| fsync-burst: 1,000-file burst duration, median | 0.40 [0.39-0.44] | 0.25 [0.20-0.31] |
| fsync-burst: device bytes | 0.33 [0.33-0.34] | 0.33 [0.32-0.34] |
| fsync-burst: device flushes | 0.49 | 0.33 |
| dpkg: iteration P50 | 0.43 [0.34-0.46] | 0.34 [0.27-0.36] |
| dpkg: iteration P99.9 | 0.62 [0.43-0.84] | 0.53 [0.36-0.76] |
| dpkg: 10,000 iterations | 0.42 [0.34-0.49] | 0.33 [0.29-0.38] |
| dpkg: device bytes | 0.17 | 0.17 |
| dpkg: device flushes | 0.50 | 0.33 |
| syncfs-1g: write phase | 9.3 [8.6-21.9] | 16.0 [9.0-20.8] |
| syncfs-1g: syncfs | 0.081 [0.060-0.087] | 0.068 [0.066-0.080] |
| syncfs-1g: write + syncfs, rate | 1.02 [0.76-1.34] | 1.08 [1.02-1.33] |
| rand-4k: cold random read P50 | 1.01 [0.87-1.10] | 1.03 [0.96-1.17] |
| rand-4k: cold random read P99 | 1.09 [0.67-1.46] | 1.15 [0.88-1.53] |
| rand-4k: 20,000 overwrites + fsync, rate | 3.09 [0.71-3.25] | 0.72 [0.64-3.03] |
| rand-4k: device bytes for the overwrites | 1.16 | 1.16 |
| rand-4k: random read after overwrites, P99 | 1.18 [0.97-1.62] | 1.22 [0.87-1.47] |
| meta: create 100,000 + syncfs | 0.13 [0.12-0.25] | 0.26 [0.12-0.27] |
| meta: cold stat of 100,000 | 1.18 [1.05-1.80] | 1.47 [1.03-1.65] |
| meta: unlink 100,000 + syncfs | 0.27 [0.26-0.55] | 0.53 [0.24-0.54] |
| meta: device bytes | 0.47 | 0.47 |

Intent-log counters for OptimalFS, identical in every run:

| Workload | Log blocks | Fsyncs that fell back to a full commit |
|---|---|---|
| page-rewrite | 4,002 | 0 |
| fsync-bg | 2,002 | 0 |
| fsync-burst | 10,000 | 0 |
| dpkg | 29,998 | 1 (the ring filled once) |
| rand-4k | 0 | 1 (20,000 changed blocks are more than the ring holds) |

The full table, with absolute values, is in the run's `bench-summary`
artifact.

## Where OptimalFS loses, and why

- **page-rewrite P50, plain: 2.1× slower.** A lone fsync of one rewritten
  block writes 2 log blocks (8 KiB) plus a flush. With the flush almost
  free on these runners, the median is set by the extra block, MAC and
  copy (we have not profiled ext4's side of this case). The tail (P99) is better on OptimalFS. Encrypted, the
  median is about even, because ext4 pays dm-crypt. It also writes 1.1 to
  1.4× the bytes. The extra block can't be packed away for this workload: the
  4 KiB of new data plus its record is more than the 4,040 bytes of
  records one log block carries. Logging only the bytes that changed would
  bring a smaller change down to one block. That is open.
- **fsync-bg whole loop: 2.4 to 3.1× slower,** although its fsyncs are
  about 13× faster at P99 and 70 to 300× faster at P99.9. OptimalFS writes the 2 GiB stream inline
  on the caller's thread once the 64 MiB dirty limit is reached, with MACs
  (or encryption) computed on that thread. ext4 hands its writeback to
  kernel threads. This is the single-threaded API showing, not the on-disk
  design. It is expected to change when the kernel wrapper adds
  background writeback (DESIGN "Not done yet", concurrency).
- **syncfs-1g write phase: 9 to 16× slower,** for the same reason. The
  total of write plus syncfs is about even (ratios 1.02 and 1.08).
- **Cold random reads, P99: 1.1 to 1.2× worse.** Reads that also need a
  tree node make a second request. Read-around (next section) makes that
  rarer, but the P99 is still above ext4's. Cold stat of 100,000 files was
  1.2 to 1.5× slower in this run, for the same reason, and is now faster
  than ext4. Keeping a directory's inodes next to its entries is a further
  candidate.
- **Random overwrites, encrypted: 0.72× the rate,** and 1.16× the bytes
  in both modes. Copy-on-write writes new tree paths with the data. The
  plain result (3.1× the rate) and the encrypted result disagree by
  machine type: the ranges span 0.64 to 3.3. This workload has no
  consistent result yet.

## After tree-node read-around

Reading a tree node together with its nearby siblings (DESIGN, "Data
structures") changes the cold-read rows. Same harness and method, 15 paired
runs per mode each: before is run 50691741189 on main at 54d3743, after is
run 51501190507 (24 Dec 2026) at c52e6f0. The two ran on different VMs, so
compare the ratios to ext4, not the absolute times between the two. Cells
are OptimalFS / ext4, median of paired ratios [range].

| Workload, metric | plain, before | plain, after | encrypted, before | encrypted, after |
|---|---|---|---|---|
| meta: cold stat of 100,000 | 0.99 [0.75-1.83] | 0.41 [0.31-0.63] | 1.55 [0.87-1.96] | 0.35 [0.31-0.38] |
| rand-4k: cold random read P50 | 1.04 [0.99-1.13] | 1.04 [1.00-1.20] | 1.02 [0.98-1.17] | 0.99 [0.95-1.02] |
| rand-4k: cold random read P99 | 1.36 [0.14-6.80] | 1.18 [0.60-1.41] | 1.30 [0.95-1.72] | 1.13 [0.70-1.65] |
| rand-4k: random read after overwrites, P99 | 1.35 [0.43-2.13] | 1.26 [0.84-2.28] | 1.44 [1.05-1.69] | 1.22 [0.96-1.68] |

The cold stat gain is clear in both modes. It took a median of 890 (plain)
and 838 (encrypted) device read requests, against 1,094 and 1,098 for ext4
and about 6,500 without read-around, and read 1.2× ext4's bytes. ext4 pays
system calls here and OptimalFS does not (see Method), so the request
counts are the firmer comparison. The P99 of random reads has a better
median in all four cells, but the ranges overlap, so this run does not
settle how much read-around helps there.

## Published syncfs bound

`syncfs` (a full commit) writes the data still dirty in memory, then the
changed metadata and the root set, with 2 flushes. `write` pushes data
out early once 64 MiB is dirty (`MountOptions::dirty_limit_bytes`), so the
data part of a commit is at most 64 MiB:

    T(syncfs) <= (min(dirty data, 64 MiB) + dirty metadata) / B + 2 * T(flush)

Here B is the device's sequential write bandwidth. Measured after 1 GiB of
new data: median 0.19 s plain and 0.30 s encrypted, worst run 0.30 s,
against 2.3 to 4.5 s for ext4, which had about 1 GiB still dirty. The
metadata term has no limit yet (there is no metadata dirty limit). A
workload that dirties metadata without bound, such as millions of creates
between commits, is not bounded by this formula. The VFS's commit rate
limit and the periodic commit keep this small in practice, but a limit in
the file system itself is still open. The cost of `syncfs` moves into
`write`: see the write-phase row above.

## Not covered yet (test plan)

- Numbers that include flush cost, on a drive with a volatile write cache:
  the reference machine, when there is one.
- Aged images, SQLite, untar, QD32 and `io_uring`, and 1 million files
  (100,000 here): these wait for the kernel, which runs the storage set.
- A scrub that reads copy 1 first, and large fsyncs through the log (no
  workload here fsyncs a large file, so DESIGN "Not done yet" item 2,
  in-place data for large fsyncs, has no data for or against it yet).
- Reproducing: `sudo DEV=/dev/loopN DISK=loopN MODE=plain OUT=r.jsonl
  fs/bench/run.sh`, then `python3 fs/bench/summarize.py r.jsonl`. The
  workflow reruns when a pull request gets the `bench` label, weekly, or by
  hand.
