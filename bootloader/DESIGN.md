# Optimal Boot: design

Optimal Boot is Optimal's own UEFI bootloader. This file covers its
internals: the boot sequence, its file formats, what it measures, the state
it hands to the kernel, how it is tested, and how each planned boot-chain
mechanism will be built inside it. The whole-system requirements it has to
meet (the chain, the TPM policy, updates, recovery) are in
[design/boot.md](../design/boot.md), and the threats in
[design/threat-model.md](../design/threat-model.md). Where this file and
boot.md disagree, boot.md sets the requirement and this file is wrong.

Every mechanism below has a status:

- **Done**: in the loader and tested in CI.
- **Planned**: designed here, not built yet.

Rules for the code:

- Clean room, written from the UEFI 2.10, ACPI 6.5, TCG PC Client and Limine
  protocol specifications. No code from other bootloaders.
- No GPL code. Crypto comes from audited RustCrypto and dalek crates
  (MIT, Apache-2.0 or BSD-3-Clause).
- Stable Rust only.
- Everything that parses untrusted bytes lives in `core/`, with no firmware
  calls, so it can be host tested and fuzzed.

## Boot sequence (done)

1. Gather entropy. In order: `EFI_RNG_PROTOCOL` (credited 256 bits), then
   `RDSEED` and `RDRAND` (8 draws each, credited 32 bits a draw), then TSC
   jitter around `Stall(1)` (mixed in, credited 0). Everything goes into a
   SHA-512 hash DRBG (`core/src/rng.rs`), so one good source is enough and a
   bad source cannot weaken the others.
2. Read `SecureBoot` and `SetupMode`, and report them.
3. Pick the slot from the loader state and write the state change first
   (item 3 below). Read that slot's `optimal-boot.conf` (at most 64 KiB)
   and `optimal-boot.conf.sig` from the loader's own volume (from `/boot`
   on a single-config volume). Verify the
   signature against the keys compiled into the loader. There is no build
   or runtime option that skips this check.
4. Parse the config strictly. Unknown statements, duplicates and bad values
   are errors, never warnings. Refuse it if its SVN is below the floor
   (Security version number, below).
5. Pick the entry: the default, or the menu if `timeout` is above 0. The
   menu chooses between signed entries only. It cannot edit a command line.
6. Read the kernel and every module. Compare each one's SHA-512 with the
   config, in constant time. If anything in steps 3 to 6 fails on a volume
   with slots, go on with the next image that can boot (item 3 below).
7. Measure the image that boots: the loader's SVN and the signing key's ID,
   the config, and the chosen entry's id and command line into PCR 8, then
   the kernel and every module into PCR 9.
8. Parse the kernel ELF, scan its Limine requests, check the base revision
   (3 to 6) and the paging mode, then pick KASLR placements. Load and
   relocate the kernel.
9. Build the page tables, the memory map and every response. Take the
   final memory map and call `ExitBootServices`, retrying up to 16 times if
   the map key goes stale.
10. Set the machine state (next section) and leave through the trampoline.

A failure with no other image to boot stops the boot with `OPTIMAL-BOOT: FATAL: <reason>` and returns
to the firmware, so it can try the next boot option. Nothing unverified ever
runs.

## File formats (done)

**Config** (`core/src/config.rs`). Printable ASCII, one statement per line,
`#` starts a comment. The first statement must be `optimal-boot-config 1`
or `optimal-boot-config 2`. Format 2 requires the global `svn <n>` (a u64);
a format 1 config has SVN 0, so any non-zero floor refuses it.

| Limit | Value |
|---|---|
| Config size | 64 KiB |
| Entries | 16 |
| Modules per entry | 16 |
| Path length | 255 bytes |
| Command line length | 4096 bytes |
| Title length | 64 bytes |
| Entry id length | 32 bytes |
| Timeout | 60 s |

Paths are absolute, plain ASCII, and may not contain `..`. Every `kernel` and
`module` line carries `sha512:<128 hex digits>`.

**Signature** (`core/src/sig.rs`). The file is 104 bytes:

| Bytes | Contents |
|---|---|
| 0..8 | magic `OPTBSIG1` |
| 8..40 | key id: SHA-256 of the 32-byte Ed25519 public key |
| 40..104 | Ed25519 signature over `"Optimal Boot config signature v1\0" ‖ SHA-512(config)` |

The domain prefix stops a signature made for anything else from being
replayed as a config signature.

**Trusted keys.** These are 1 to 8 Ed25519 public keys, compiled in from
`OPTIMAL_BOOT_PUBKEYS` at build time. Changing them means a new, signed
loader binary.

## Measurements (done)

| PCR | Event (EV_IPL, SHA-256 bank required) | Order |
|---|---|---|
| 8 | `optimal-boot svn loader=<n> config-key=<64 hex>` | first |
| 8 | the whole config file | 2 |
| 8 | `optimal-boot entry <id> cmdline <cmdline>` | 3 |
| 9 | the kernel file, then each module file in config order | after PCR 8 |

The firmware measures the loader binary itself into PCR 4, and the Secure
Boot state and certificates into PCR 7.

If the SHA-256 bank is off, or a measurement fails, the loader boots with a
warning: sealed secrets will not unlock, so failing safe is automatic. If
there is no TPM, it boots unmeasured and says so. CI (`tpm` case) replays
the event log against the PCRs, and checks that the PCR 9 kernel digest is
the SHA-256 of the kernel and that the SVN event comes first in PCR 8. The
`measured` Secure Boot case and the `measured` SVN case compare PCR 8 with
a replay computed on the host.

## Handoff (done)

The loader speaks the Limine protocol, base revisions 3 to 6, and answers
these requests:

- Bootloader info, firmware type, executable command line, executable file
  and executable address.
- Stack size, HHDM, paging mode (4 or 5 levels), entry point and memory map.
- Framebuffer, modules, RSDP, SMBIOS, EFI system table, EFI memory map, TPM
  event log, date at boot, bootloader performance, TSC frequency, entropy,
  keep IOMMU, and MP (see "Multiprocessor start" below).
- Optimal Boot's own boot slot request (not in the Limine spec; item 3).

**Memory protection beyond the spec:**

- No page is ever both writable and executable.
- The HHDM is non-executable.
- The only executable page outside the kernel is one read-only handoff page
  at `kernel_virt_base - 4 KiB`, which the trampoline leaves through and
  where the parked APs wait.

**KASLR:**

- The virtual base comes from at least 512 equally likely 2 MiB slots for
  PIE kernels.
- The physical placement is random.
- The HHDM base is random.

**Machine state at entry:**

- RFLAGS is exactly `0x2`.
- PICs masked. On the I/O APICs, Fixed and Lowest Priority pins are masked,
  plus NMI and ExtINT pins from revision 5.
- From revision 5, the local APIC is enabled with SVR `0x1FF`, TPR 0, its
  LVTs masked and its LINT NMIs wired from the MADT. Every VT-d unit has
  translation and interrupt remapping off, and AMD-Vi is off, unless the
  kernel asks to keep the IOMMU.

The local APIC counts as present if CPUID says so **or** a MADT exists,
because CPUID's APIC bit mirrors the global enable that firmware may have
cleared. A re-enable that does not stick (some CPUs need a reset) means the
APIC is not available, and the loader leaves it alone.

## How it is tested (done)

- **Host tests** of `core/`, in debug (overflow checks on) and release:
  - config, ELF and relocations
  - memory map and page tables
  - Limine request scanning
  - ACPI
  - KASLR ranges and the DRBG

  Seeded random tests cover the config parser, the ELF parser and
  relocator, the request scanner, memory maps and page tables.
- **Conformance kernel** (`conformance/`). This kernel checks every handoff
  promise from the hardware's side: page-table walks, W^X probes caught by
  its own IDT, PIC, I/O APIC, local APIC and IOMMU registers, ACPI
  placement, the TPM log, the TSC frequency against the PIT, modules and the
  command line.

  Every CI case boots it under Optimal Boot **and** under Limine v11.4.1,
  the reference. A check that fails only under ours is our bug. One that
  fails under Limine is a bug in the check, or a Limine bug confirmed
  against the spec.

  Under Limine only spec promises are checked. Optimal Boot's stronger
  promises are the `ob-` checks.
- **Firmware-quirk injector** (`quirk/`). OVMF is tidier than real firmware,
  so this test-only EFI app boots first. Through a hooked ExitBootServices,
  it leaves the machine the way sloppy firmware would:
  - PICs and every I/O APIC pin unmasked
  - odd TPR, SVR and LVTs
  - x2APIC on, or the APIC globally off
  - VT-d and AMD-Vi on

  Then it chain-loads the loader under test. A run only counts if the
  injector's report shows every requested quirk took.
- **Secure Boot and tamper tests** (`scripts/secureboot-case.sh`). These run
  on OVMF's Secure Boot build, with throwaway PK, KEK and db keys made fresh
  on each run:
  - The db-signed loader boots, and reports Secure Boot on.
  - With swtpm, PCR 8 and 9 as the loader reads them back equal a replay
    computed on the host from the config, entry, kernel and module bytes.
  - The firmware refuses (`Access Denied`, and our banner never appears):
    - an unsigned loader
    - a loader signed by an untrusted key
    - a signed loader with one byte changed
    - a signed loader whose Authenticode hash is in dbx
  - The loader refuses, each with its own message:
    - a changed kernel or module
    - an edited config
    - a config signed by a key it does not trust
    - a missing signature
- **Mutants** (`scripts/loader-mutants.sh`). There are 15 one-line breaks of
  the machine-state code, and each must make its quirk case fail.
- **Known Limine divergence.** With the APIC globally disabled by firmware,
  Limine v11.4.1 leaves it disabled (SVR `0xF`). Revision 5 requires it
  enabled with SVR `0x1FF`, so the `quirk-apic-off` case runs under Optimal
  Boot only.

## BIOS stage (parts 1 and 2 done: boots the kernel)

`bios/` is Optimal Boot for machines without UEFI (boot tier B4 in
boot.md). Part 1 runs everything up to a verified kernel file; part 2 hands
over to it through the same code as the UEFI loader (`handoff/`, below).
Still to come: TPM measurement (TCG BIOS INT 1Ah).

**Stage 1** (`bios/src/stage1.s`) is the 440 bytes of MBR code. It needs
the INT 13h extensions, loads stage 2 to 0x8000 in 32 KiB requests (3 tries
each, with a drive reset between), checks the `OBSTAGE2` magic and jumps
to it. The installer records stage 2's LBA (offset 0x1A8) and sector count
(0x1B0), and, because INT 13h counts in the disk's own sectors, how many
sectors make 32 KiB (0x1B2) and how many 16-byte paragraphs one sector is
(0x1B4). Any failure prints `OPTIMAL-BOOT: FATAL: stage 1: ...` and calls
INT 18h, so the BIOS tries the next boot device.

**Stage 2** (`bios/src/stage2.s`, then Rust) enables A20 (BIOS call, then
port 0x92, each checked by a wrap-around test), refuses CPUs without long
mode, and enters long mode on an identity map of the first 4 GiB. Rust
replaces that with tables that also map every E820 range above 4 GiB, so
files can be loaded anywhere. BIOS services are reached through a thunk
that drops to real mode, runs `INT n` with interrupts on, and comes back.
A long-mode IDT turns any CPU exception into a fatal message instead of a
reset.

Memory below 1 MiB while it runs:

| Range | Use |
|---|---|
| 0x00000-0x004FF | IVT and BIOS data area (never written) |
| 0x00500-0x00FFF | variables shared with real mode |
| 0x01000-0x07BFF | real-mode stack |
| 0x07C00-0x07DFF | stage 1 |
| 0x08000-0x6FFFF | stage 2 and its .bss (the linker script enforces the limit) |
| 0x70000-0x7FFFF | disk bounce buffer (refused if the EBDA reaches it); its first page is the APs' start page once every file is read |

All of 0x00500-0x7FFFF is reported to the kernel as bootloader-reclaimable.

**What it checks, in order:**

1. Stage 2's own CRC-32 against the installer's header, before anything
   writes to it. This catches a damaged or half-written install. It is not
   a security check: on BIOS nothing verifies stage 2, and that is what B4
   means. (The GDT's accessed bits are preset, so the CPU never changes
   the bytes under the check.)
2. The E820 map, converted by `core/src/e820.rs`: disabled entries (ACPI
   3.0 attribute bit 0 clear) are ignored, non-volatile and unknown types
   are reserved, type 5 is bad memory, usable RAM is rounded inwards to
   whole pages and everything else outwards, and overlaps go to the most
   conservative type through the same `memmap::build` the UEFI loader
   uses. Fuzzed against a byte-exact reference: a page is reported usable
   only if every byte of it is usable in every entry that touches it.
3. The boot volume. The installer records it in stage 2's header: a GPT
   unique partition GUID, or an MBR partition number, plus its first LBA.
   GPT headers and entry arrays are CRC checked (`core/src/part.rs`); a bad
   primary falls back to the backup with a printed warning; both bad, a
   duplicate GUID, or a partition that moved is a refusal.
4. The FAT12/16/32 file system (`core/src/fat.rs`, read-only, long names):
   every BPB field and cluster number is range checked, a directory walk
   stops at the spec's 65 536 entries, and a file read never follows more
   clusters than its size needs, so a looped chain cannot hang the boot.
5. From here as on UEFI: the config signature, strict parsing, the menu,
   and each file's SHA-512, with the same core code.

**The handoff** (`handoff/`, shared). From the verified kernel file on,
both loaders run `handoff::finish`: the ELF load with KASLR, the Limine
requests, the memory map, the page tables (checked the way the CPU will
walk them), the responses, PIC, I/O APIC, local APIC and IOMMU state, the
MP request, and the trampoline. Firmware-specific steps come through a
small trait; on BIOS they are:

- Memory map: the E820 regions, with every stage 2 allocation and the low
  stage area as bootloader-reclaimable, through the same `memmap::build`.
  Leaving the firmware only stops BIOS calls; the map cannot change after.
- ACPI: the RSDP is searched for in the first 1 KiB of the EBDA, then
  0xE0000-0xFFFFF, on 16-byte boundaries, and taken only if its checksums
  hold (ACPI 6.5, 5.2.5.1). SMBIOS: the `_SM3_` and `_SM_` entry points in
  0xF0000-0xFFFFF, each with its checksums (and `_DMI_` for 2.1).
- Date: the CMOS clock, read between updates and until two readings
  agree, BCD or binary, 12- or 24-hour, with the FADT's century register
  when there is one; taken as UTC.
- Framebuffer: VBE 2.0+ modes with a linear framebuffer, direct colour and
  16, 24 or 32 bits per pixel; the one asked for, else the display's EDID
  preference, else 1024x768, else the largest. None (headless) is fine.
- APs: started from the first page of the bounce buffer.
- Firmware type `X86BIOS`; no EFI system table or EFI memory map.

Anti-rollback: the same SVN floor as the UEFI loader, checked right after
the config is parsed and before any file it names is read.

Not measured: the BIOS stage does not use the TPM yet (TCG BIOS INT 1Ah is
a later part), and says so. Not supported yet: logical MBR partitions, the
CD image written to a USB stick (its MBR has no stage 1 yet), and
`timeout` countdowns timed by anything but INT 15h AH=86h.

**CDs** (`bios/src/stagecd.s`, `core/src/eltorito.rs`). One disc boots on
both kinds of firmware from one copy of the files: UEFI boots the FAT image
in the El Torito boot catalog's entry for platform 0xEF, and the BIOS entry
is the CD's own stage 1 plus stage 2, which looks that same UEFI entry up
in the catalog and reads the config and kernel from its FAT image. So there
is no ISO 9660 reader. The BIOS loads the boot image's first 2048-byte
sector; it finds the rest through the standard boot information table that
ISO tools fill in, retries a read 6 times (a disc may still be spinning
up), and stops with `OPTIMAL-BOOT: FATAL: CD stage 1: ...` as stage 1 does.
The catalog's checksum, key and record order are checked, at most 256
records are read, and an image LBA outside the disc is refused; the entry's
16-bit sector count is ignored, because it cannot describe an image of
32 MiB or more (UEFI 2.10, 13.3.2.1), and the FAT's own size bounds the
volume. The AH=41h extension check is skipped for CDs, since a BIOS may
answer it for hard disks only. The last session of a multi-session disc is
not looked for: the boot record is read at sector 17.
`optimal-boot-install cd-image` writes the BIOS boot image and
`scripts/cd-image.sh` makes the disc.

**Sector sizes.** 512 and 4096 bytes. The installer takes the size from the
kernel for a block device (and refuses a `--sector-size` that disagrees); an
image file is 512 unless told otherwise. It records the size in stage 2's
header, and stage 2 reads with that size, not with the one INT 13h AH=48h
reports: stage 1 already loaded stage 2 by counting in it, and stage 2's CRC
matched, so it is what the BIOS really does. If the BIOS reports another
size, that is printed as a warning and its sector total is ignored too. A
disk that turns up with the other sector size (moved behind a USB bridge
that translates, say) stops in stage 1 with `stage 2 missing`. A BIOS must
itself support the disk: SeaBIOS boots 4 KiB-sector NVMe, which is what the
tests use.

**Installer** (`install/`): `optimal-boot-install bios --image <ELF>
--disk <path> --partition <N>`. Stage 2 goes into the GPT BIOS boot
partition (exactly one required) or the MBR gap before the first
partition. Only bytes 0-439 of sector 0 are written, so the disk signature
and partition table are never touched. Everything is checked before
anything is written, and every write is read back.

**Tests:** `scripts/bios-case.sh` boots the stage under SeaBIOS: GPT and
MBR disks with FAT12, FAT16 and FAT32; PIIX IDE, AHCI, virtio-blk, NVMe,
USB and SCSI; 4 KiB-sector NVMe disks (GPT and MBR, each FAT type, a
damaged primary GPT, a damaged stage 2, and an image shown with the wrong
sector size, both ways); CDs on AHCI, IDE, USB and SCSI (and five that must
be refused: a tampered kernel, a damaged or missing stage 2, no boot
information table, no UEFI image in the catalog); 128 MiB and 6 GiB (files above 4 GiB); KASLR off; the menu;
8 CPUs; no display; and ten damage cases (tampered kernel, module and
config, missing or foreign signature, damaged or missing stage 2, stage 1
not installed, a damaged primary GPT, both GPTs damaged), each of which
must stop with its own named error. Every good case boots the conformance
kernel (built with `OB_FIRMWARE=bios`) and must pass all its checks; the
`limine` cases boot the same kernel through Limine's BIOS stage, the
reference. `scripts/bios-mutants.sh` checks that each of 22 deliberate
breaks of the stage is caught by a case.

## Planned mechanisms

The eight items below are the loader's share of boot.md. Each lists its
format, its order and its test. The tests are written before the code, and
each must fail before its code lands.

### 1. Merkle root of the system image on the command line

- The system image's root hash, geometry (block size, data size, tree
  offset) and salt go on the entry's command line, as
  `optimal.image=sha256:<64 hex>,bs=4096,size=<bytes>,tree=<offset>,salt=<64 hex>`.
  The command line is inside the signed config, so the value is both
  verified (the signature) and measured (PCR 8 event 3). The loader needs no
  code of its own for this. The kernel parses the value and checks the
  blocks.
- One loader rule is added: an entry whose `kernel` has the
  `requires-image` flag must have exactly one `optimal.image=` on its
  command line, or the config is refused at parse time. This stops a signed
  config that forgets the root from booting an unverified image.
- Tests: a host test refuses a config missing the root or with two roots. A
  boot with one changed hex digit of the root fails the signature check. A
  boot of a correctly signed config whose image has a flipped block is
  refused by the kernel (Phase 4 test).

### 2. Security version number and anti-rollback (parts 1 to 3 done)

**Done** (`core/src/svn.rs`, `svn.txt`, `scripts/svn-case.sh`):

- **Config:** format 2 requires `svn <n>` (a u64). Format 1 still parses,
  as SVN 0.
- **Loader:** `bootloader/svn.txt` (shared by the boot stages through `build-support/svn.rs`) holds `LOADER_SVN` and `MIN_CONFIG_SVN`,
  compiled in next to the trusted keys (both 1 today). The environment
  variables `OPTIMAL_BOOT_LOADER_SVN` and `OPTIMAL_BOOT_MIN_CONFIG_SVN`
  override them for test loaders only. Release builds use the file.
- **Measurement:** the first PCR 8 event, made once an image has passed every
  check, is the text
  `optimal-boot svn loader=<n> config-key=<key id>` (the key id is the
  SHA-256 of the Ed25519 public key, 64 lowercase hex digits). The event
  data is the text itself, so a host replay can rebuild it.
- **Floor rules** (`svn::floor`), the same for every source:
  - TPM counter and base present with their recorded names:
    `max(MIN_CONFIG_SVN, counter − base)`. A counter below its base cannot
    happen on an intact TPM, so it is treated as a cleared TPM.
  - B2 floor variable present and well formed:
    `max(MIN_CONFIG_SVN, variable)`.
  - Otherwise (nothing set up yet, a cleared TPM, a missing or corrupt
    variable): `max(MIN_CONFIG_SVN, highest SVN among the bootable configs
    on the ESP)`, so the floor is never above the newest config that can
    boot unless the built-in minimum is.
- **Rule:** a config below the floor is refused before any file it names is
  read: `OPTIMAL-BOOT: FATAL: /boot/optimal-boot.conf: config SVN <s> is
  below the floor <f> (<rule>); reinstall from signed media`. Otherwise the
  console prints `SVN: loader <n>, config <s>, floor <f> (<rule>)`.
- **Tests:** host tests work the rules by hand and fuzz them against a
  model (never below the minimum; an authority ignores the ESP; without one
  the floor never shuts out the newest config unless the minimum does).
  `scripts/svn-case.sh` boots: a config at the minimum (boots), SVN 0
  (refused), a loader built with minimum 5 against configs 5, 4 and
  2^64 − 1, and a swtpm boot whose PCR 8 must equal a host replay with the
  SVN event first. Four mutants of the floor code must each be caught by a
  case.

**Done, part 2: the TPM counter (B1)** (`core/src/tpmnv.rs`,
`loader/src/tpm.rs`, `scripts/tpm-nv.py`):

- **Where.** The counter is the NV index `0x01B00B00` and its base
  `0x01B00B01`, in the owner range of the TCG handle registry
  (`0x01800000` to `0x01BFFFFF`); the SRK is the persistent key
  `0x81000001`. The handles are compiled in. Phase 4b's first-boot sealing
  defines the indexes there, and install refuses a TPM where another owner
  already uses them.
- **Reading.** Before any file the config names is read, the loader sends
  `TPM2_NV_ReadPublic` and then `TPM2_NV_Read` (8 bytes at offset 0, the
  index authorising itself with an empty password) for each index, and
  `TPM2_ReadPublic` for the SRK, through TCG2 `SubmitCommand`. A TPM that
  answers retry, yielded or testing gets the command again, up to 8 times
  10 ms apart. Responses are parsed strictly: the header size must cover
  exactly the fields the command defines.
- **What Optimal defines** (the contract for Phase 4b; every bit outside
  the optional set must match exactly):
  - both: name algorithm SHA-256, data size 8, the TPM's name equal to
    SHA-256 of the public area, `TPMA_NV_WRITTEN`, `TPMA_NV_AUTHREAD`
    (empty authValue: the values are not secret, only writes are guarded)
    and `TPMA_NV_NO_DA` (so a dictionary-attack lockout cannot hide the
    floor);
  - the counter: `TPM_NT_COUNTER`; never orderly (an orderly counter can
    jump forward at a TPM reset), platform-created or `AUTHWRITE` (an
    empty-password write would let anyone raise the floor);
  - the base: an ordinary index with `WRITEALL`, `WRITEDEFINE` and
    `WRITELOCKED`, so it was written whole once and cannot change until it
    is undefined; its 8 bytes are a big-endian u64, the order
    `TPM2_PolicyNV` compares in;
  - optional on both: `OWNERWRITE`, `OWNERREAD`, `POLICYWRITE`,
    `POLICYREAD`, `POLICY_DELETE` (the authPolicy is per release key and,
    on `-pm` machines, per machine, so the loader cannot check it).
- **Clear detection (settled 3 Dec).** Every record the loader could
  compare names with is writable by root (the loader state) or cannot be
  authenticated before capping (the header block), so the loader compares
  the indexes with the compiled-in rules above, never with a record. Root
  cannot define or undefine an index (the owner secret is wrapped only by
  the recovery key, and the loader disables an empty platform hierarchy),
  so rules it cannot change are enough. The outcomes:
  - both indexes as defined: floor = max(minimum, counter − base);
  - neither present: "not set up yet", or "cleared" if the loader state
    records an SRK name (only a system that set its TPM up writes one);
    both use the newest-config rule, so a forged record changes the
    warning, never the floor;
  - one present, either not as defined, a value that cannot be read, or a
    counter below its base: cleared or tampered with (newest-config rule,
    and a `TPM: WARNING` line);
  - `TPM2_NV_ReadPublic` failing other than "no such handle": unreadable
    (newest-config rule and a warning); no TPM at all counts as "not set
    up" or "cleared" the same way as no indexes.
  - The SRK is compared with the name the loader state records only for a
    warning. A wrong name never lowers the floor: boot.md's test where root
    writes a wrong SRK name and the floor stays counter − base is the
    `tpm-root-srk` case.
- **Limit.** Someone who clears the TPM from firmware setup and redefines
  both indexes exactly as above (with a base giving floor 0) and the SRK,
  and writes the new SRK name into the loader state, is not detected by
  the loader: the floor is then the built-in minimum, which is the most a
  clear can ever reach. The warning in that case comes from Phase 4b:
  every sealed object is gone, so nothing unseals and no anti-phishing
  code is shown.
- **Tests:** host tests work the commands, the three parsers, the
  attribute rules (each required bit removed, each forbidden bit added)
  and the outcomes by hand, and fuzz the parsers (damaged responses never
  panic) and the attribute rule against a model. `scripts/svn-case.sh`
  adds seven swtpm boots. `scripts/tpm-nv.py`, a second encoder of the TPM
  commands, first raises a scratch orderly counter to 10^6 and undefines
  it, so the real counter starts above 10^6 as on a well-used TPM, then
  defines the counter and a base of counter − 7: config 7 boots at floor 7,
  6 is refused, 9 boots with the floor still 7 (the ESP never raises it), a
  base above the counter and an unlocked base read as cleared, no indexes
  with a recorded SRK name reads as cleared, and a wrong recorded SRK name
  warns while 6 is still refused. Five mutants (counter not read,
  attributes ignored, a counter below its base trusted, the record able to
  lower the floor, the record ignored) must each be caught by a case.

**Done, part 3: the B2 floor variable** (`core/src/floorvar.rs`,
`scripts/bootstate.py floor`):

- **Where.** `OptimalBootFloor` under Optimal Boot's vendor GUID
  (`3cca6d73-d5eb-4d0b-bcf8-d3a3ab403d90`, the loader state's), with the
  attributes non-volatile and boot-services access, exactly. Read only
  when there is no TPM; on a machine with one the TPM rules above decide,
  whatever the variable says.
- **Format.** 20 bytes: the magic `OPTFLR01`, the floor as a little-endian
  u64, and the CRC-32C of those 16 bytes. The CRC catches a damaged store,
  not an attacker.
- **Not a UEFI authenticated variable (settled 3 Dec).** The loader is what
  writes it, at the second stage of a raise (A/B part 2), so a signing key would have to
  sit on the machine, readable by the same pre-`ExitBootServices` code
  that can already write a boot-services variable. The protection is the
  missing `RUNTIME_ACCESS`: the OS cannot read, write or delete the
  variable, and any variable the OS creates under that name must carry
  `RUNTIME_ACCESS`, so the loader refuses every other attribute set
  (runtime, authenticated-write, append, volatile). This is boot.md's
  stated B2 limit: it holds against the OS, and against physical attackers
  only with owner keys.
- **Outcomes:** well formed with the right attributes: floor =
  max(minimum, variable). Missing: "not set up yet" (or "cleared" if the
  loader state records an SRK name, so the TPM was removed or disabled).
  Damaged, wrong attributes or unreadable: the newest-config rule and a
  `Floor: WARNING` line.
- **Tests:** host tests work the 20 bytes by hand (floor 7, CRC checked
  against `bootstate.py`'s separate CRC-32C), flip every bit, try every
  attribute set, and fuzz the round trip and single-byte damage.
  `scripts/svn-case.sh` adds six OVMF boots with the variable written by
  `bootstate.py`, floor 7: config 7 boots, 6 is refused, 9 boots with the
  floor still 7, the variable with `RUNTIME_ACCESS` and one with a flipped
  CRC bit are ignored with the warning, and with a TPM present a variable
  of 9 is ignored. Four mutants (variable not read, attributes ignored,
  CRC ignored, variable read with a TPM) must each be caught.

**Not done yet:**

- **Raising the TPM counter:** the kernel's part (boot.md, "Updates"). The
  loader leaves the request alone on a machine with a TPM, and does not yet
  hand the kernel the SVNs it found in the other images. Raising the
  variable is done: see "Raising the floor" in item 3.
- **Key revocation:** a revoked config-signing key is removed from the
  trusted set by a loader SVN bump. Its key id is in PCR 8, so the TPM
  policy also sees which key signed. A config signed by a key the loader
  does not trust is already refused (the `foreign-config` Secure Boot case).

### 3. A/B slots, a 3-try counter and a recovery entry (part 1 done)

boot.md ("The system image", "Boot counting", "Recovery image") sets the
requirements; this is how the loader meets them.

**Done** (`core/src/bootstate.rs`, `loader/src/slots.rs`,
`scripts/slots-case.sh`):

- **Layout.** `/EFI/optimal/slot-a/` and `slot-b/` each hold a signed
  `optimal-boot.conf` (with its own SVN) and the files it names.
  `/EFI/optimal/recovery-1/` and `recovery-2/` hold the two recovery
  copies. A volume with neither slot config is a single-config install read
  from `/boot`, with no boot counting (test images, removable media; boot.md
  gives B4 no boot counting either).
- **State** is a 256-byte record (layout in `bootstate.rs`: magic
  `OPTBST01`, a version, the active slot, tries left per slot, good and bad
  flags per slot, the loader tries counter, the hibernation image's slot,
  a pending "commit SVN n" request, the RTC offset, the SRK name and the
  PK, KEK and db digests of the last good boot, then a CRC-32C). It lives
  in two non-volatile, boot-services-and-runtime UEFI variables,
  `OptimalBootState1` and `OptimalBootState2`, under Optimal Boot's vendor
  GUID `3cca6d73-d5eb-4d0b-bcf8-d3a3ab403d90`. The loader reads the valid
  one with the higher version and writes the next state to the other, so a
  power cut during a write leaves the previous state. Every reserved byte
  must be zero and every field in range; a variable with other attributes
  is ignored. Neither valid gives slot A on trial with 3 tries.
- **Order**, before any config is read:
  1. A pending hibernation image boots the slot that made it, writing
     nothing (unless that slot is marked bad).
  2. If the active slot is usable (not bad, and good or with a try left),
     boot it. Otherwise, if the other slot is usable, make it active.
     Otherwise boot the recovery image.
  3. Booting a slot that is not marked good uses one try. The new state
     (version + 1) is written before anything else is read.
  4. If that write fails, boot the slot last marked good, never a slot on
     trial; with none good, the recovery image. A version at its maximum is
     handled the same way. The loader never loops.
- **Recovery** boots the newest of the two copies whose config is valid and
  at or above the floor.
- **Handed to the kernel** through Optimal Boot's own request (ID words
  `0xd4c356a6a6a69520 0x1c01867cea2b2121` after the common magic,
  layout `protocol::BootSlot`): the booted slot (none, A, B, recovery-1
  or recovery-2), the reason (good, trial, fallback, resume, both failed,
  version exhausted, write failed, newer, unusable), the version of the state now in the
  variables (so user space writes the next one), the slot's tries left
  and, since revision 1 of the response, which copy of the loader is
  running (other, A, B or fallback; see "Loader updates"), and since
  revision 2 the floor stored in the TPM counter or the floor variable (0
  with neither). The boot disk's GPT GUID is not repeated: the executable file
  response already carries it, and the slots share the kernel's ESP. The
  BIOS stage and single-config volumes answer "none".
- **Floor without an authority** (item 2: no TPM counter or floor
  variable to read). The newest config that can boot sets the floor,
  wherever it is, so it also has to be what boots:
  1. After this boot's choice is made as above, the loader reads the
     signed configs of the other slot and the recovery copies. One counts
     if its SVN is higher than the choice's, its default entry's kernel and
     modules match their hashes, and it can boot now. The files of configs
     that are not newer are not read, since they cannot raise the floor.
  2. "Can boot now" leaves out a slot that is bad or out of tries, so a
     security update that hangs does not lock out the slot it falls back
     to, and a slot on trial when the state cannot be written. The state is
     root-writable, but this gives nothing away: whoever can forge it can
     also delete the newer config.
  3. If one counts, the newest boots instead (a slot before a recovery copy
     of the same SVN) with the reason "newer". A slot on trial uses one of
     its tries, written first; the first choice gets its try back; a
     pending hibernation image is given up.
- **An image that cannot boot gives way to the next one that can.** The
  config or its signature is missing or damaged, a file of the chosen entry
  is missing or does not match its hash, or the config is below the floor.
  The loader prints why, then takes the other slot if it can boot now, else
  the newest recovery copy; without a floor authority it takes the newest
  image first, since that one sets the floor. An image is only taken if its
  config is at or above the floor and its default entry's files match.
  - A slot on trial uses one of its tries, written first. A damaged slot on
    trial keeps the try it used, so it runs out of them. The loader does
    not mark a slot bad: a failed read can pass, and the flag is user
    space's. The kernel is told the reason ("unusable").
  - Each round rules out the directory that failed, so the loader stops
    after at most the four there are, with the first failure's message. A
    single-config volume has nowhere else to go and stops at once.
  - Nothing is measured until an image's files are loaded and checked, so
    PCR 8 and 9 hold the image that boots and nothing of a refused one.
- **Safe-mode entry.** An entry whose command line has the word
  `optimal.safe=1` is a safe-mode entry (the same signed word tells the
  kernel). It cannot be the default entry: its boots use no try, so booting
  it unasked would turn boot counting off.
  - The menu offers it for 5 s, even with `timeout 0`, when an earlier
    start seems to have failed: the slot is on trial and has used a try
    before this boot, or this boot is a fallback from the other slot.
  - A slot's try is used and written before its config is read, so a hang in
    the loader still counts. Picking safe mode then writes the state again
    with the try given back. If that write fails, the try stays used and
    the loader says so. Flags and the floor are never touched.
- **Loader updates (the loader's part).** The loader has two copies of its
  own, `\EFI\optimal\loader-a\optimal-boot.efi` and
  `\EFI\optimal\loader-b\optimal-boot.efi`, each with a `Boot####` entry,
  and a third at the firmware's fallback path `\EFI\BOOT\BOOTX64.EFI`. An
  update is written over the copy that is not running and started once
  through `BootNext`. The firmware deletes `BootNext` before it starts the
  entry (UEFI 2.10, 3.1.2), so a new loader that hangs is followed by the
  old one from `BootOrder` on the next boot, and one the firmware cannot
  load is followed by the old one on the same boot. `BootOrder` changes
  only after user space has marked the new copy good.
  - The loader's part is to know which copy it is, from the directory in
    its own loaded-image path, and to tell the kernel, so user space can
    tell a trial that worked from one that fell back. It never writes
    `BootNext`, `BootOrder` or a `Boot####` entry.
  - All copies read the same slots and the same loader state.
- **Raising the floor (no TPM).** The second of boot.md's two stages. After
  the first, user space leaves "commit SVN n" in the state. The next normal
  boot settles it once the image to boot is loaded and checked:
  1. It reads the signed configs of both slots and both recovery copies. If
     all four verify and are at SVN n or above, it writes n to
     `OptimalBootFloor`, reads it back, then clears the request. A variable
     that is damaged or that the OS made is deleted first.
  2. If one is older or does not verify, the request is cleared, the floor
     stays and the console says so. A variable already at n or above is
     never lowered; only the request is cleared.
  3. If the power goes between the two writes, the next boot finds the
     variable at n and clears the request. If either write fails, the
     request stays for the next boot.
  - A resume from hibernation, a safe-mode boot and a machine with a TPM
    leave the request alone.
  - The OS cannot read the variable, so the kernel is told the stored floor
    in the boot slot response. That is how user space learns whether its
    request was granted or dropped.
  - A forged request can only raise the floor to an SVN that every image on
    the machine already meets. On a machine with no floor variable yet, the
    raise replaces the newest-config rule with n, which may be lower than
    the newest config; whoever can forge the request could also delete that
    config.
- **Not trusted for security:** a forged state can only pick between
  signed, above-floor slots and the recovery image.
- **Tests:** host tests work the record layout and every decision by hand,
  fuzz decode (only what encode writes is accepted), decide (against a
  model) and a torn write (old or new state, never anything else), and
  simulate the hanging update. `scripts/slots-case.sh` boots OVMF with a
  persistent variable store that `scripts/bootstate.py`, a second encoder
  of the record, sets and reads: no state, a good slot, an update whose
  kernel never gets marked good (three boots of B, then A), a bad flag, both
  slots failed (the newer recovery copy), both failed with the newer copy's
  config torn (the older copy), a torn
  second variable and a newer second variable. Two more cases boot through
  the firmware-quirk injector with `setvar-fail`, which makes every
  SetVariable on the vendor GUID return EFI_OUT_OF_RESOURCES (a full
  variable store) until ExitBootServices and counts the refusals: slot B
  on trial with A good boots A and leaves the state as it was, and with no
  state at all (no slot ever good) the newer recovery copy boots. A case
  only counts if the injector reports at least one refused write. Every
  case also checks what the conformance kernel was handed (slot, reason,
  state version, tries left) against values worked out by hand. Seven
  cases put a higher SVN outside the slot chosen first: it boots if it can
  (slot B, a recovery copy, both slots on trial), and does not count if it
  is out of tries, has a kernel that does not match its hash, is on trial
  while state writes are refused, or a floor variable exists. Eight
  cases damage images or put them below the floor and check what boots
  instead, the tries, the refusal when nothing is left, and (with a swtpm)
  PCR 8 and 9 against a host replay of the image that booted. Three cases
  cover the safe-mode entry: offered, picked with real key presses through
  QEMU's monitor, and not shown for a good slot. Four cases cover the
  loader copies, with the boot entries and `BootNext` set by
  `scripts/bootstate.py loaders`: a trial of copy B runs once and the next
  boot is copy A, a copy B that hangs after `ExitBootServices` (the
  injector's `hang`) is followed by copy A, a copy B cut short is refused
  by the firmware and copy A runs on the same boot, and with both copies
  gone the fallback copy boots. Eleven cases cover the floor raise: granted
  (and the boot after it), granted with no variable yet, on a trial boot
  and over a variable the OS made; dropped for an older image and for a
  config that does not verify; already done; and left alone when writes are
  refused, on a resume, in safe mode and with a TPM. Thirty-six mutants must
  each be caught by a case.

**Not done yet:**

- A power cut during the state or floor write on a real boot (the torn-write
  property is tested on the host; the failing write is tested on a boot).
- Offering safe mode after a slot already marked good crashes or fails its
  health check: that needs user space to leave a note in the loader state
  (F13, Phase 12).
- Falling back from a kernel whose files match but that the handoff refuses
  (a malformed ELF, or no room for it): the loader stops with an error.
- Loader updates, user space's part: writing the new copy, its `Boot####`
  entry and `BootNext`, using the loader tries counter in the state, and
  changing `BootOrder` once the new loader is marked good (boot.md,
  "The system image"; stand-in at Phase 4b, update client at Phase 7).
- A boot test of a new loader that stops with its own error during its
  trial. It returns to the firmware after a key press or 30 s, and the
  firmware should go on to `BootOrder`, so to the old copy.

### 4. PIN entry page

- When the config's entry has `unlock pin`, the loader asks for the PIN on
  the UEFI text console, before `ExitBootServices`. It reads
  `SimpleTextInput` keys (this works with USB keyboards through the
  firmware), echoes `*`, and allows 4 to 64 characters.
- The PIN goes into one dedicated 4 KiB page of `LOADER_DATA`. A new
  Optimal-specific request hands its address and length to the kernel. The
  kernel zeroes the page after use.
- Every other copy (the key buffer, the line buffer) is zeroed with volatile
  writes before handoff. The page is not in the HHDM's executable set and
  is mapped non-executable.
- The PIN is never measured, logged or printed.
- **Tests:**
  - The conformance kernel finds exactly one copy of a test PIN in memory:
    in the PIN page, and nowhere else in the memory map's usable or
    bootloader-reclaimable memory.
  - The swtpm log holds no PIN bytes.
  - A PIN longer than 64 characters is refused before handoff.

### 5. Microcode module

- **Config:** a module line with the string `microcode` marks the vendor
  microcode blob. It is hash pinned like every module and measured into
  PCR 9 before the kernel's other modules. The loader itself never applies
  microcode: the kernel does it on every CPU, as boot.md says.
- The loader refuses a config with two `microcode` modules.
- **Tests:**
  - A host test refuses two microcode modules.
  - The conformance kernel checks that a `microcode` module arrives first
    in the module response, byte exact.

### 6. Release keys, TUF style

- The config-signing key is a delegated role under the offline root, as
  boot.md describes. The loader's part is to accept configs during a
  rotation.
- Signature format 2 (`OPTBSIG2`) holds 1 to 4 signatures, each as
  `key id ‖ Ed25519 signature`. It verifies if at least one is by a trusted,
  unrevoked key. Signatures by unknown keys are skipped, and malformed
  entries refuse the whole file.
- The rotation order is the one in boot.md:
  1. Re-sign the other slot and the recovery entry.
  2. Update the loader.
  3. Raise the floor.
- **Tests:**
  - A dual-signed config boots on a loader trusting either key.
  - A config signed only by a revoked key is refused.
  - A malformed second signature refuses the file.
  - A power cut at each step of the order leaves a bootable machine.

### 7. Secure Boot paths, shim and owner keys, with dbx and SBAT tests

- **Binary:**
  - The loader gets a `.sbat` PE section (`sbat,1`, then
    `optimal-boot,<generation>,...`).
  - It sets the `NX_COMPAT` DLL characteristic.
  - Every section is either writable or executable, never both. A CI check
    reads the PE headers to enforce this.
- **Under shim:** the loader is started by shim, which verifies it against
  the Optimal certificate. Shim's protocol is used to verify nothing else,
  because the loader checks the kernel and modules itself through the
  signed config.
- **Owner keys:** the loader is signed directly by an owner db key.
- **The platform hierarchy:** if firmware left the TPM platform hierarchy
  enabled, the loader disables it (`TPM2_HierarchyControl`) before
  `ExitBootServices`.
- **Pre-boot DMA:** with the IOMMU kept, the loader sets deny-all
  translation tables before `ExitBootServices`. The only exceptions are the
  RMRRs and the firmware framebuffer, read-only. The order is:
  1. All firmware I/O.
  2. The deny-all tables.
  3. `ExitBootServices`.
  4. Re-check and re-arm, because EDK2's VT-d driver turns translation off
     in its own ExitBootServices handler.
- **Tests (OVMF secure-boot builds with enrolled variable stores):**
  - Done, with owner-style test keys (see the testing section): the signed
    loader boots; an unsigned, wrongly signed, tampered or dbx-listed loader
    is refused; a tampered kernel, module or config, a foreign config key
    and a missing signature are refused.
  - Planned: under Microsoft keys with shim, the signed loader boots.
  - Planned: an SBAT generation bump stops an old loader (path 1).
  - The VT-d DXE driver test shows translation still on at handoff when
    the kernel asked to keep the IOMMU.

### 8. Fuzz every parser

These parsers read untrusted bytes:

- config and signature
- ELF and relocations
- Limine request scanning
- ACPI: RSDP, XSDT, MADT, DMAR, IVRS, FADT
- the TCG event log
- the firmware memory map
- device paths, in the loader and the quirk injector

All of them live in `core/`. Device paths came last: the loader and the
quirk injector now measure a firmware path node header by node header with
`devpath::measure` (bounded at 4 KiB) and hand the measured bytes to
`core/src/devpath.rs`.

Coverage-guided fuzzers (libFuzzer, AFL) need a nightly toolchain or
sanitizer runtimes, which the stable-only rule rules out for CI gating. So
the gate is seeded structured mutation on stable:

- Each parser gets a generator for valid inputs and a mutator: byte flips,
  truncation, length-field lies, out-of-range offsets, duplicates.
- Each parser is checked against a property: it never panics, and every
  accepted input satisfies the parser's invariants (a re-check or
  re-serialisation round trip).
- Each PR runs 10^5 cases per parser. The nightly soak runs 10^8 with a new
  base seed each night, and prints the seed on failure. Signature cases sign
  and verify (about 100 times the cost of a case of the other parsers), so
  they run a tenth of that: 10^4 per PR, 10^7 nightly.
- The runs use the `fuzz` build profile: release speed with overflow checks
  and debug assertions on, so arithmetic that would wrap silently in the
  shipped loader panics and is caught.
- A crash found anywhere becomes a fixed regression case.

**Today:** config, ELF, request scanning, memory maps and page tables have
seeded random tests. The signature, ACPI, TCG log and device-path parsers
have the generator, mutator and property above (`core/src/fuzzkit.rs`). For
ACPI, TCG logs and device paths the generator also gives the answer a
correct parser must report, and the valid-input test checks it exactly.
Measured locally with the `fuzz` profile, 10^6 cases take 1 to 15 seconds
per parser test, one thread each. At that rate the slowest test needs about
25 minutes for 10^8 cases; the tests run in parallel, and the nightly job
has a 300-minute limit.

What this work found, each now a fixed regression test:

- ACPI: a table placed at the top of the 64-bit address space with a length
  running past 2^64 made `addr + offset` wrap. A debug build panicked; the
  release loader would have read low memory as if it were the table (for
  example as DMAR remapping units). Every range is now checked to fit before
  it is read.
- ACPI: a FACS was accepted on its length field alone, so a stray FADT
  pointer made random memory a range the kernel must keep mapped. The
  `FACS` signature is now required.
- TCG log: the header was not checked against the PC Client Platform
  Firmware Profile. A first event other than PCR 0 / EV_NO_ACTION, a
  duplicate algorithm, a digest size of 0, a size that contradicts the TCG
  Algorithm Registry for a known algorithm (SHA-256 declared as 20 bytes),
  or vendor info running past the event is now refused, since every later
  event is sized from this header. Event offsets near `usize::MAX` no longer
  wrap.
- Device paths (found while moving the walker into `core/`, then pinned by
  a test): the quirk injector copied every instance of a multi-instance
  path before appending the next loader's file node, giving a path that
  names the wrong file. Both users now stop at the first End node, End
  Instance included, and the whole-disk prefix is the path before the first
  media node.

## Boot media (done)

Conformance cases `cd`, `usb`, `nvme` and `virtio` boot from each kind of
medium QEMU's q35 offers besides SATA (`small` and the rest use SATA), under
ours and under Limine. `ob-boot-volume` checks what the kernel is told about
the volume. These are QEMU's emulated controllers; real hardware is not
covered yet.

## Multiprocessor start (done)

With the MP request present, the loader starts every enabled processor in
the MADT and parks it for the kernel, as the Limine protocol describes.

- **Which processors:** enabled MADT entries (types 0 and 9) in table order,
  each APIC id once. Online-capable ones are left for the OS. In xAPIC mode
  ids above 254 are left out, because an xAPIC IPI cannot name them. The BSP
  is always reported; if the MADT does not list it, it comes first with UID
  `u32::MAX`. The logic is `core::mp::select`, unit tested and fuzzed
  against a model.
- **x2APIC:** on when the kernel asks and the CPU has it. If the firmware
  left it on and the kernel did not ask, it is turned off. If that is
  impossible (the platform locked it, or an APIC id needs it), the boot is
  refused before leaving the firmware, as the spec requires. Without the MP
  request the APIC mode is left as the firmware set it.
- **Start-up:** one AP at a time after ExitBootServices: INIT, 10 ms,
  start-up IPI, 200 us, a second start-up IPI if it has not run yet (Intel
  SDM Vol. 3A 8.4.4.1). That is about 10 ms per AP, so a 64-CPU machine
  spends about 0.65 s here. The start page is a loader-code page below
  1 MiB. Its real-mode code goes to long mode on the firmware's page tables
  (a below-4 GiB copy of the top level if needed). Then Rust code on the AP
  sets the APIC mode, copies the BSP's MTRRs (SDM 11.11.7.2 and 11.11.8),
  and from base revision 5 sets up the local APIC exactly as on the BSP.
  Finally it runs the handoff trampoline with a Block of its own: the final
  page tables, CR0, CR4, EFER, PAT, its own GDT (a loaded TSS descriptor is
  marked busy, so it cannot be shared), and the IDTR, LDTR and TR state.
- **Parking:** the AP ends in a loop in the handoff page. It stores its
  stack pointer in `reserved` (this tells the BSP it is parked) and waits
  for `goto_address`. It reloads CR3 before jumping, to drop TLB entries for
  the identity pages the BSP has removed since. Each AP gets a stack of the
  requested size in bootloader-reclaimable memory, with a 0 return address,
  like the BSP. The BSP removes the identity mappings only after every AP
  has parked.
- **Failures:** an AP that does not park within 5 s is sent INIT again,
  which stops it, and is left out of the response. The loader prints how
  many were left out. If there is no memory below 1 MiB, only the BSP is
  reported, with a printed warning.
- **Tests:** the conformance kernel releases each AP in turn and checks
  its RDI, stack, segments, CR0, CR3, CR4, EFER, PAT, RFLAGS, GDT, IDTR,
  LDTR and TR (base revision 5 and later), APIC mode and id, LAPIC state,
  MTRRs and `extra_argument`. It also checks the response against its own
  reading of the MADT. Cases: `smp` (8 CPUs, base revision 5), `smp-r3`
  (4 CPUs, base revision 3), and `smp-x2apic` (8 CPUs asking for x2APIC;
  needs KVM). `quirk-x2apic-mp` has the firmware leave x2APIC on with the
  MP request not asking for it, so the loader must turn it off (KVM).
  `quirk-x2apic` and `quirk-apic-off` leave the MP request out, so they
  still test LAPIC set-up in the firmware's own APIC state. Every other
  case has one CPU and checks a BSP-only response.
  All run under ours and under Limine.
- **Not covered yet:** more than 255 CPUs (x2APIC-only ids), firmware with
  x2APIC locked, and real hardware.

## Not yet: BIOS

- A BIOS stage is next. Until it lands, BIOS machines boot with Limine,
  which is boot tier B4 in boot.md.
