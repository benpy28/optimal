# Drivers: trust tiers, hardware access, isolation and recovery

## What safe Rust does and doesn't buy

Optimal is a **memory-safe in-kernel component architecture**. Drivers and
subsystems written in safe Rust can't corrupt memory through use-after-free,
buffer overflows or data races, which removes the biggest class of kernel
security bugs. It is **not** a hardware isolation boundary like a microkernel's
separate address spaces. A safe-Rust component in the kernel still runs with
full privilege, and can still:

- exhaust memory, CPU time or interrupt capacity,
- deadlock, or hold a lock too long,
- get state transitions wrong (a logic bug is still a bug),
- race with hardware or with other CPUs in ways the type system doesn't see,
- program a device to DMA into memory it shouldn't touch,
- inherit bugs from `unsafe` code in the core or in a dependency.

And safe Rust is **not a defence against a hostile author**: the compiler has
known open soundness bugs that safe code can exploit, and `build.rs` scripts
and procedural macros run arbitrary code at build time. So in-kernel tiers are
for code we wrote or fully audited, and anything else runs in its own process.

## Trust tiers

| Tier | Runs where | Who may write it | Isolation | Use for |
|---|---|---|---|---|
| 0. Core | kernel | us only; `unsafe` allowed, audited, proof targets in [verification.md](verification.md) | none (it is the TCB) | paging, interrupt controllers (local APIC, I/O APIC), the timer hardware, context switch, the IOMMU, the TPM, the driver interface itself ([core.md](core.md)) |
| 1. Trusted drivers | kernel | us only; `#![forbid(unsafe_code)]` | type system, own IOMMU domain, budgets | hot-path drivers we write and test hardest: NVMe, AHCI, the framebuffer, virtio |
| 2. Restricted drivers | kernel | us, or vendored code we audited line by line; `forbid(unsafe_code)`, no `build.rs` or proc macros | as tier 1, plus: own kernel threads, no core spinlocks, every resource through revocable handles, a panic or stack overflow outside core code poisons and stops the component instead of crashing the kernel ([core.md](core.md)) | first-party drivers that are less mature or for less-tested hardware |
| 3. User-space drivers | own process | anyone, any language | hardware address-space isolation plus its own IOMMU domain; crash restarts the process | third-party drivers, anything that parses untrusted input by default (below), printers, scanners, experimental hardware |

Tier 2 and tier 3 drivers use the **same message interface** (below), so a
driver can move between them without a rewrite. That is also why tier 2,
despite being in the kernel, talks through queues instead of direct calls:
the copy-then-validate discipline and revocable handles are what make a clean
kill and restart possible.

**Placement rule.** A driver that parses input an attacker can control (a
device, the network, a file system image) goes in tier 3, unless it meets the
promotion thresholds below, which every in-kernel parser of attacker input
must meet **before the phase that ships it closes**. That puts these in tier 3
at first: HID report-descriptor parsing (the in-kernel HID paths handle only
the fixed boot-protocol keyboard and mouse formats and, from Phase 6, the
keyboard reports of internal I2C-HID laptop keyboards), USB class drivers other
than mass storage's transport layer, the 802.11 and Bluetooth protocol
stacks, foreign and removable file systems ([storage.md](storage.md)),
webcams, and the network configuration services. Device-facing drivers we keep in tier 1 for speed
(NVMe, AHCI, xHCI, the GPU core) are no exception: they must meet the
thresholds before their phase closes, because a malicious device that crashes
a tier-1 driver crashes the kernel. The TCP/IP stack stays in the kernel for
speed under the same rule. Wi-Fi and Bluetooth are split on every machine:
a small tier-2 transport part (rings, DMA, firmware loading; for Bluetooth
also the link-key store and HID channel routing, "Bluetooth" below; no other
frame parsing), which must meet the thresholds, and a tier-3 802.11 or
Bluetooth stack.

**Promotion on evidence, with numbers.** A driver is allowed in the kernel
(or moves towards more trust) only after: 10^9 device-side fuzz executions
with no open crash, 90% branch coverage of its code under fuzzing, 30 days in
the nightly soak with no fault, and a review. A tier-3 driver that becomes
performance critical is audited and rewritten into tier 2, not just
promoted.

**Input trust.** The kernel tags every input event with the device that
produced it. Each device's tier-3 HID driver runs in its own process (one
process per device), so a malicious device that takes over its process can't
read or forge another device's events. The secure-attention key and answers
to prompts are accepted only from in-kernel parsers (PS/2, the boot-protocol
USB paths and the in-kernel I2C-HID keyboard parser, each meeting the
thresholds; a USB keyboard only as "Device authorization" below allows,
including its rule before Phase 6) or from a per-device HID process whose
device passed the typed-code confirmation in [threat-model.md](threat-model.md);
never from Bluetooth or a 2.4 GHz receiver unless the user opts that keyboard
in by name ("Device authorization" below). PIN entry on resume
uses only the in-kernel paths, because user space is frozen. Test: a
compromised Bluetooth stack or HID process injects the secure-attention key
and approves a prompt, and both fail (Phase 6; extended to the compositor's
prompts in Phase 7).

**Placement of the drivers in the roadmap** ("3 → 2" means tier 3 until it
meets the thresholds):

| Driver | Phase | Tier |
|---|---|---|
| Local APIC, I/O APIC, HPET, TSC deadline, ACPI timer | 1 | 0 |
| Minimal PCI: ECAM/MCFG config access, bus walk, ACS and capability parsing, Bus Master Enable control | 1c | 0 |
| IOMMU (Intel VT-d via DMAR, AMD-Vi via IVRS) | 1c | 0 |
| ACPI table parsing (safe crate over byte slices) | 1c | 1 |
| AML interpreter | 1c | hosted by the core on the boot thread with an operation budget until Phase 2, its own budgeted thread from Phase 2, the tier-2 framework from Phase 4a (below) |
| Framebuffer; 16550 serial (from Phase 1 the clock-drift exchange with a host-side timestamper, from Phase 2 timestamping a PPS pulse on the DCD pin, [scheduler.md](scheduler.md)) | 1 | 1 |
| PS/2 keyboard | 4a | 1, thresholds required |
| PCI(e) enumeration policy, hotplug, AER/DPC, `_OSC`, APEI/GHES and EDR handling | 4a | 1 (config space and MSI tables stay in tier 0) |
| NVMe, AHCI, each with its in-driver controller reset path (faults, below) | 4a | 1, thresholds required |
| virtio-blk | 4a | **2**: the first tier-2 driver, so the restart machinery is exercised from Phase 4a |
| TPM 2.0 (CRB, TIS) | 4b | 0 (MMIO and the TPM service, which alone holds raw TPM access) and 1 (protocol, a safe crate) |
| Polled xHCI boot-protocol keyboard reader (8-byte boot reports only, no HID report descriptors); writes Intel XUSB2PR and USB3_PSSEN when it starts so the ports route to xHCI; stops when the Phase 6 xHCI driver binds | 4a | 1, thresholds required |
| xHCI host controller and hub logic | 6 | 1, thresholds required |
| EHCI, OHCI and UHCI host controllers (until then left with the firmware, IOMMU section) | 6 | 1, thresholds required |
| USB boot-protocol keyboard and mouse | 6 | 2, thresholds required |
| Full USB HID (report descriptors), other USB classes (audio, video, serial) | 6 | 3 → 2, one HID process per device |
| USB mass storage transport | 6 | 2, thresholds required |
| Thunderbolt/USB4 connection manager, and an ICM driver for controllers whose firmware runs the connection manager | 6 | 2, thresholds required |
| virtio-net, Intel and Realtek Ethernet | 6 | 3 → 2 (fuzzed to the thresholds within Phase 6) |
| Wi-Fi and Bluetooth transport (rings, DMA, firmware loading; Bluetooth link keys and HID channel routing; no other frame parsing) | 6 | 2, thresholds required |
| USB and Bluetooth device authorization ("Device authorization" below) | 6 | 1 in the USB hub logic, 2 in the Bluetooth transport; thresholds required |
| 802.11 and Bluetooth protocol stacks | 6 | 3 (PCIe radios on D2 machines: see the IOMMU section) |
| HD Audio | 6 | 2 |
| DSP audio: Intel SOF/AVS, AMD ACP, SoundWire (the microphones of most laptops since 2019) | 6 | 2, thresholds required; the DSP firmware is in the TCB ([threat-model.md](threat-model.md)) |
| USB Audio Class 2 | 6 | 3 → 2 |
| Intel AMT/ME provisioning reader (MEI/HECI client; reads state only, "Out-of-band management" below) | 6 | 3 |
| Intel IPU6 MIPI camera (until it lands, the reference laptop uses a UVC camera) | 10 | 3 → 2 |
| Embedded controller, battery, backlight, lid and power buttons | 6 | 2 |
| I2C controllers (Intel LPSS and AMD DesignWare) and the I2C-HID keyboard parser for internal laptop keyboards (keyboard reports only) | 6 | 2, thresholds required |
| I2C-HID touchpads | 6 | 3 → 2 (HID report descriptors) |
| virtio-gpu, simple framebuffer DRM | 7 | 1 |
| Real GPU (see below) | 8 | split: 1 (core), 2 (display and power programming), 3 (management) |

## Hardware access: the only doors

Drivers in tiers 1 to 3 touch hardware only through typed handles the core
gives them. Tier-1 and tier-2 drivers never see a physical or bus
address; a tier-3 driver sees only IOVAs in its own domain.

- **`MmioRegion`** for each BAR listed in the driver's capability set, with
  bounds-checked, width-typed reads and writes. When a read returns all ones
  (what a removed PCIe device returns), the core confirms by reading the
  device's Vendor ID; if that is all ones too, the read returns a "device
  gone" error instead of data, so a surprise removal can't make a driver loop
  or index out of bounds on garbage, and registers that legitimately read all
  ones still work. A non-posted read to a dead device stalls the CPU until
  the completion timeout, and a stalled CPU takes no interrupt whatever its
  interrupt flag says. So the core sets Completion Timeout in Device Control
  2 of every root port and device to the 1 to 10 ms sub-range of range A
  where Device Capabilities 2 lists it (otherwise the shortest listed range
  of at least 1 ms, named in the boot log), because shorter timeouts fire
  spuriously on L1.2 exit, behind Thunderbolt and on IOMMU walk misses;
  no read of a PCIe endpoint BAR or of ECAM is issued in any
  non-preemptible section (interrupts off, preemption off, or a spinlock
  held; LAPIC, I/O APIC, HPET and IOMMU registers are not PCIe reads and
  are exempt; the IPI-acknowledgement spin with preemption off lasts at
  most 20 µs, [scheduler.md](scheduler.md) "Device stalls"); and the handler threads of devices that can be hot-removed
  (below an external port or a hotplug-capable port) run on the
  "removable-device core" ([scheduler.md](scheduler.md) "Device stalls").
  Platforms that escalate a
  completion timeout to a machine check instead of returning all ones are
  handled under "Hotplug, errors and external devices". User mappings of
  a hot-removable device's BARs (Mesa CPU mappings of an eGPU's VRAM, a
  tier-3 driver process) can stall whichever CPU reads them; they are
  excluded from the stall gate and named as the exposure "removable-device
  BAR stalls" on the scorecard. Test (Phase 4a
  gate): surprise removal (`device_del`) of an NVMe device under load in
  QEMU, and on the reference desktop a Thunderbolt/USB4 NVMe enclosure
  whose power a relay cuts under load; the worst stall on any CPU is
  published, and the real-time gate under stalls is the one
  [scheduler.md](scheduler.md) defines.
- **The MSI-X table and pending-bit array are never writable by a driver**,
  even though they live in a device BAR. The core alone programs them;
  otherwise a driver could aim interrupts at any CPU and vector. When the
  table shares a 4 KiB page with registers the driver needs, that page is
  left out of the driver's mapping (tier 3) or of its `MmioRegion` (tiers 1
  and 2), and the driver reaches its other registers through an explicit
  `mmio_write(handle, offset, width, value)` call (and a matching read),
  which the core checks against the table and PBA ranges, as VFIO does. Nothing
  is trapped, so the core needs no instruction decoder; the cost is
  benchmarked per device.
- **`IoPorts`** for the port ranges of that device only.
- **`IrqHandle`**: the core allocates MSI/MSI-X vectors (or routes INTx),
  acknowledges the interrupt, and wakes the driver's handler thread
  ([scheduler.md](scheduler.md)). Drivers never run in hard-interrupt
  context and never touch the APIC. A level-triggered or legacy line stays
  masked from the hard interrupt until the handler thread says it's done. A
  legacy line is never shared between drivers of different tiers; if the
  hardware forces it, the lower-trust device is polled instead.
- **`DmaBuffer<T>`, `DmaPool` and `DescRing<D>`**: memory the core
  allocated, pinned and mapped into the device's IOMMU domain. Buffers are
  whole pages or come from a pool whose pages hold only that device's
  buffers, so no other kernel data shares a page with a DMA buffer. Memory
  the device reads addresses from (submission queues, descriptor and TRB
  rings, virtqueues, device contexts) is a `DescRing<D>`: the driver writes
  typed descriptors `D` whose address fields are `Iova` values (the address
  the device sees), and an `Iova` can be built only from a granted
  `DmaBuffer` or streaming-map handle, with offset and length checked
  against it; the driver has no raw byte access to that memory. NVMe PRP
  lists and SGLs are built the same way, by typed builders. Registers that
  take a DMA address (NVMe ASQ/ACQ, ring base registers, xHCI DCBAAP) are
  core-only: they are left out of the driver's `MmioRegion`, and the core
  writes them only from a `DmaBuffer` handle. So a tier-1 or tier-2 driver
  can't express an arbitrary device address. Tier-3 drivers get raw ring
  memory and rely on the IOMMU alone.
- **Streaming maps** for zero-copy I/O: page-cache and user (`O_DIRECT`)
  pages can be lent to a device for one request. The frame keeps its owner
  (the memory object) and gains a recorded DMA pin; it can't be freed or
  remapped while pinned, and the pin is released only after the unmap's
  invalidation completes. This avoids a bounce copy on every disk and
  network I/O ([verification.md](verification.md) targets 2 and 10, both
  extended to streaming maps at 4a). Each
  map carries a direction: to-device maps are read-only in the IOMMU,
  from-device and bidirectional maps are writable. A buffer that doesn't
  cover whole pages is bounced when the device is external (IOMMU section)
  or its driver is tier 3, so the rest of the page is never exposed.
  Long-term pins of encrypted-volume page cache (io_uring fixed buffers,
  GPU userptr and dma-buf objects) are revoked at panic lock (F4 in
  [features.md](features.md)): io_uring fixed buffers keep their
  registration, lose their pin and are re-pinned at unlock; the GPU core
  gets an invalidate callback that unmaps the pages from GPUVM before the
  pin drops, preempting the context or, after 50 ms, killing it (a GPU
  whose contexts can't be preempted is a named residual); any other
  long-term pin is a named residual. Tests: an io_uring fixed-buffer
  canary (Phase 5 gate) is absent from the dump after panic lock and the
  frozen app's fixed-buffer I/O works after unlock; a GPU userptr canary
  is absent with a context that ignores preemption killed within 50 ms
  (Phase 8 gate).
- **Config space** reads go through the core; writes are allowed only to a
  per-device-class list of registers, never to another function or to any
  register on the core-only list. The core-only list, for every function:
  BARs and the ROM BAR; the command register's Bus Master Enable and Memory
  and I/O Space decode bits (its other bits pass, so power methods such as
  Optimus `_OFF` work); a type-1 header's primary, secondary and subordinate
  bus numbers and its memory, prefetchable and I/O windows (renumbering a
  bus changes the requester ID a device's DMA carries); the MSI and MSI-X
  capabilities; ACS; Device Control (Phantom Functions Enable) and Device
  Control 2; the ATS, PRI, PASID and SR-IOV capabilities; the vendor
  registers of every ACS-quirk entry (IOMMU section); and on the host
  bridge, the VT-d base (VTBAR) and the AMD IOMMU capability base, which
  would relocate or disable the IOMMU. The same filter handles config writes
  from AML (below).

## The IOMMU, from Phase 1

- **What stops DMA.** A device's own Bus Master Enable (BME) bit is a request
  to the device, which a malicious device ignores. DMA is stopped only by
  clearing BME on the bridge or root port above the device, and by the
  IOMMU; a device's own BME is cleared too, for well-behaved devices, but no
  rule relies on it. Root-complex integrated devices (the iGPU, CNVi Wi-Fi,
  integrated Thunderbolt) have no bridge above them, so only the IOMMU stops
  them.
- **Pre-boot protection.** From `ExitBootServices` until the kernel's IOMMU
  tables are live in 1c, the kernel image, the page tables Limine built and
  everything 1a and 1b allocate are exposed unless DMA is already blocked.
  D1 requires **firmware pre-boot DMA protection that maps per buffer**:
  `EDKII_IOMMU_PROTOCOL` backed by the IOMMU (EDK2's `IntelVTdDxe`, or the
  AMD equivalent), so during boot a device reaches only the buffers its
  firmware driver `Map()`s. Optimal Boot detects it by locating the
  protocol and recording, at its first instruction, Intel GSTS.TES and
  PMEN or AMD IommuEn plus the DMAR or IVRS DMA_CTRL_PLATFORM_OPT_IN flag,
  and passes the record in the hand-off; under Limine (before 4b) the core
  reads the same registers at entry, so there protection counts only on
  firmware that keeps translation or PMRs on through `ExitBootServices`
  (a stated requirement of the 4a D1 reference machine). PMRs count only
  if they cover: the core reads PLMBASE/PLMLIMIT and PHMBASE/PHMLIMIT and
  checks that every page the kernel and the loader occupy lies inside them
  (EDK2, for example, leaves its DMA buffer pool outside them, so a loader
  page there is a hole, reported as a boot DMA window).
  Optimal Boot (Phase 4b) keeps the firmware's tables for all firmware I/O
  (disk reads, the PIN through `ConIn`, the TPM). After the last firmware
  I/O and before `ExitBootServices` it enables Intel PMRs over the pool
  (the loader's secrets and hand-off pages), the loader and the kernel,
  and clears BME on every bridge and root port (both vendors; those on the
  firmware display's path keep it, the named exposure below); then calls
  `ExitBootServices`; then loads its own deny-all tables, built by the
  same pure crate as the kernel's (on AMD through the blocking
  intermediates, "Multi-word entries" below), before handing over. Bridge
  BME stays clear; the kernel sets it again per device (bring-up order,
  below). Root-complex integrated devices have no bridge, so in the gap
  around `ExitBootServices` nothing stops them unless
  translation stays on through it; otherwise the boot names an
  "EBS-gap window (integrated devices)" (PMRs over the pool block device
  reads, not patched firmware code copying the pool out).
  The menu, the disk-read order and fallback are in [boot.md](boot.md)
  "DMA before the kernel".
  A machine that meets every other D1 condition but lacks per-buffer
  firmware protection is **"D1 with pre-loader window"**, not clean D1:
  a device can patch firmware code that later runs with the PIN live, and
  the boot log, Settings and the scorecard name a "pre-loader DMA window
  (firmware code)". Where no usable IOMMU exists the boot is D2 with a
  named "pre-loader secret DMA window"; the loader still sets the PMRs,
  where they exist, over the pool, the loader and the kernel. A Limine
  boot with no protection at hand-off names a "boot DMA window"
  ([threat-model.md](threat-model.md)). Tests (Phase 4b gate): on OVMF
  with `IntelVTdDxe`, the vfio-user device DMAs continuously across
  `ExitBootServices` and 0 reads or writes of the pool land; a PMR set
  with a hole over a loader page is reported as a boot DMA window; in a
  boot without per-buffer protection, the vfio-user device posing as the
  boot disk controller patches `ConIn`'s code and the boot reports the
  pre-loader DMA window (firmware code); on the FPGA board in the D1
  reference machine (hardware test below), a DMA scan of memory while the
  PIN prompt and the unseals run finds the PIN canary and the TOTP key
  and M 0 times.
- **Bring-up order (1c).** The core walks the PCI buses (through ECAM from
  the ACPI MCFG table) and clears BME on every bridge and root port and then
  on every function, except the IOMMU's own function, the firmware display
  and the bridges on its path (below), and USB controllers still owned by
  the firmware and the bridges on their paths (below). A bridge's BME is set
  again only when the first device below it is assigned a domain. UEFI
  boot-services memory and Limine's bootloader-reclaimable memory are not
  reclaimed until BME is cleared and the IOMMU is live, because a device
  the firmware left running may still DMA into them.
- **USB controllers stay with the firmware until their driver starts.** A
  USB host controller is taken over from the firmware (the xHCI/EHCI/OHCI
  ownership handshake, which ends the firmware's legacy keyboard emulation)
  only when the Optimal driver that runs it starts: the polled xHCI reader in
  4a, the full host-controller drivers in Phase 6. Not every controller
  says in configuration space whether the firmware still uses it, so every
  UHCI, OHCI, EHCI or xHCI function whose BME the firmware left on counts
  as firmware-owned. Until then it and the
  bridges on its path (AMD chipset USB sits behind the chipset's bridges,
  add-in cards behind a root port) keep BME, and it gets its own domain that
  maps only its RMRRs, so firmware legacy emulation keeps feeding the
  in-kernel PS/2 path for the 4a passphrase on machines whose only
  controllers are EHCI, OHCI or UHCI or sit behind a bridge. Firmware that
  declares no RMRR or IVMD for its emulation buffers (common on AMD) faults
  in that domain: on the first IOMMU fault from a firmware-owned xHCI
  controller the core takes it over and, from 4a, starts the polled reader
  at once (before 4a it leaves the controller idle and logs "firmware USB
  keyboard lost"), and a faulting EHCI, OHCI or UHCI controller is named
  in the boot log as "firmware USB keyboard lost" (the passphrase then
  needs PS/2 or an xHCI port). When its driver starts, the bridges' BME follows the normal rule. On Intel 7- and 8-series
  chipsets the ports route to EHCI until XUSB2PR and USB3_PSSEN are written,
  so the xHCI reader writes both when it starts on such a chipset. Tests:
  QEMU `usb-ehci` and `piix-uhci` controllers, and a `qemu-xhci` behind a
  `pcie-root-port`, are left with the firmware, BME on along their path, in a
  domain holding only their RMRRs (1c gate); a USB keyboard on a USB 3 port
  of a 7- or 8-series Intel machine and on an AMD chipset USB port types the
  passphrase (4a gate); on the AMD reference machine booted with a test
  option that ignores IVMD entries, the controller faults, the polled
  reader takes over and the passphrase is typed (4a gate).
- **Taking over an IOMMU that is already on.** If the DMAR table sets the
  DMA-protection opt-in flag, or Intel Protected Memory Regions are enabled,
  they stay on until the kernel's tables are live; the PMRs are turned off
  (PMEN cleared, PRS checked) only after translation runs on the kernel's
  root table. If translation is already on at hand-off (GSTS.TES set by the
  firmware, Optimal Boot or a previous kernel), the core never turns it off
  and never changes the translation table mode (RTADDR_REG.TTM, legacy or
  scalable), which the hardware doesn't allow while translation is on: it
  builds its root table in the inherited mode, loads it with SRTP while
  translation stays on, then does a global context-cache and IOTLB
  invalidation. On AMD-Vi, where the device-table base must not be
  reprogrammed while IommuEn=1, the core keeps the inherited device table
  (its pages stay reserved for the life of the boot) and rewrites its
  entries in place, the firmware display's scanout range and the RMRRs
  mapped first, with an invalidation between the steps of each write
  (below). If the memory map gives that table's memory to the kernel as
  free, the kernel has written over it by the time it looks, and what the
  unit lets through is chance; and if the control register has anything on
  past bits 12:0, the table may be in several parts (DevTblSegEn), which
  rewriting one part would leave open. Only in these cases is IommuEn cleared, and set again
  with the kernel's own table, after bus mastering is off on every device
  that isn't a named exception, with a warning in the boot log.
  Three AMD register fields are unconfirmed, because the text of sections
  3.4 and 3.4.x of specification 48882 couldn't be read when the code was
  written: IASup (INVALIDATE_IOMMU_ALL works) and HATS (page-table levels)
  in the extended feature register, and DevTblSegEn in the control
  register. The kernel depends on none of them: it empties caches entry by
  entry, uses 4 levels, which the first edition already has, and
  treats every control bit past 12 alike. Reading those register tables in
  the current specification, and a boot on an AMD machine whose firmware
  leaves the unit on, would confirm them. Optimal Boot
  builds its tables in the mode the kernel will choose (next bullet), so a
  loader hand-off never forces the kernel into the other mode.
- **Translation mode, PASID and PRI.** On Intel, with translation off at
  hand-off, the core uses scalable mode where ECAP.SMTS=1 and legacy mode
  otherwise; both are implemented and both are covered by target 10. In
  scalable mode every present context entry points to a PASID directory
  whose only present entry is the RID_PASID entry (second-stage
  translation, PGTT=010b), with Page Request Enable 0, so a request with any
  other PASID faults; in legacy mode requests with a PASID are blocked by
  the hardware. On AMD-Vi every device table entry has GV=0 and PPR=0, so
  PASID-tagged requests and page requests are refused. In every device the
  PASID and PRI capabilities' enable bits stay 0, and only the core can
  write them (config space, above). Interrupt remapping: every Intel IRTE
  has SVT=01, SQ=00 and the exact requester ID the device's MSIs arrive
  with, except that a device behind a PCIe-to-PCI bridge (whose MSIs may
  carry either alias, below) gets SVT=10 with the bridge's bus range, so
  a device can't trigger another device's vector by borrowing its handle
  (devices behind one such bridge are one group anyway); on AMD-Vi
  each device table entry has its own interrupt remapping table, so an MSI
  is looked up only in its sender's table.
- **Interrupt remapping, as built (1c4b3).** It is turned on before the
  timer is set up, so at that moment no pin or message is in use except
  NMIs the firmware wired to an I/O APIC pin, which are masked while it
  happens. (Turning it on later would need every live source moved to the
  new format while it fires.)
  On Intel each unit has one table of 4096 entries. The first ones belong
  to the I/O APIC pins the unit handles, one per pin for good; a device's
  message gets a free one when it is claimed. The table starts out empty,
  which blocks everything. Then: mask the pins, load the table (SIRTP),
  empty the interrupt entry cache, turn compatibility-format interrupts
  off, turn remapping on, read back that IRES is set and CFIS clear, and
  put the pins back. Changing an entry clears its present bit and
  invalidates it first, and invalidates again after it is filled in, which
  units with caching mode need. Destinations are 32 bits wide (EIME) only
  where the kernel runs the local APIC in x2APIC mode and the unit has EIM.
  On AMD each source that may interrupt has a table of 256 entries, one
  per vector, and an entry keeps the vector it is looked up by. So messages
  and I/O APIC entries stay as they are, and an EOI, which finds its pin by
  the vector, still does. Only the 32-bit entry format with 8-bit APIC IDs
  is used; a CPU with a higher ID is refused as a target. NMIs, which no
  table entry can carry, pass only for an I/O APIC that has an NMI pin.
  All other requester IDs have IntCtl=00b.
  If the firmware's table leaves out an I/O APIC the kernel uses, its
  messages would be blocked along with the keyboard, so nothing is
  remapped, on any unit, and the boot log says that any device can then
  raise any interrupt; the same line appears if the units have no
  remapping. Such a machine is D2 (below). If it leaves out an HPET, only
  the HPET's own messages are refused, and it uses an I/O APIC pin instead.
  Not confirmed: the layout of Intel's entries, table address register and
  invalidation descriptor, and of a remapped I/O APIC entry, and the number
  of AMD's INVALIDATE_INTERRUPT_TABLE command, couldn't be read in the
  specifications when the code was written; they were written from
  knowledge of them, and work in QEMU. The AMD entry fields were read in
  the older edition of the specification, 34434 rev 1.20.
  What QEMU 8.2 can't show: its Intel unit lets compatibility-format
  messages through even when it reports them blocked; its AMD unit turns
  every level-triggered interrupt it remaps into an edge, whatever RqEoi
  says, so there the kernel's own clearing of Remote IRR does the EOI's
  work; neither unit's ACPI table names the HPET, so messages
  claimed for one are tested with edu in its place, not with a real HPET; and no test there has shown that a missing
  invalidation of an interrupt entry would be noticed. A boot on a real Intel and a real AMD machine has to
  confirm all of these.
  The 1c test: edu, the test device, raises an interrupt it was given,
  then forges others by writing to the message address: a vector or entry
  that is free, an I/O APIC pin's, another device's, and its own after it
  was given back. Only the one it was given arrives.
- **Domains, as built (1c, with the test DMA driver).** A driver claims a
  device, which turns on its bus mastering and that of the bridges above
  it; dropping the claim turns them off again, except bridges another
  claimed device or a firmware-run one needs, and blocks the device's
  requester IDs. Devices firmware still runs can't be claimed. Functions
  that share a requester ID, directly or through others, are one group and
  one domain, and so are functions that can reach each other without
  passing the unit (next item). A group's domain and its page tables are kept for
  good, so a buffer a driver leaks stays mapped to memory no one reuses.
  Addresses given to devices are first-fit pages from 1 MiB to 4 GiB,
  only where the machine has RAM and outside the group's firmware
  reserved ranges: a bridge would send an address inside a device's memory
  window to that device, past the unit, and no such window overlaps RAM.
  One unmapped page follows each buffer. A buffer's memory is freed only
  after the domain's translations were invalidated and the unit reported
  that done, which on Intel also waits for requests under way; if the unit
  doesn't answer, the memory is leaked, with a warning. The whole domain is
  invalidated each time, not single pages: simpler, and its cost is not
  measured yet. A device no unit covers gets its buffers from a region of
  4 MiB that holds nothing else, by physical address.
  Values are copied in and out of a buffer, never borrowed, because the
  device may change them at any time. Not built yet: `DescRing`, streaming
  maps and pools smaller than a page.
- **ACS and groups, as built (1c).** Before the IOMMUs are set up, and also
  with none, the kernel turns on the five ACS fields named below on every
  function that has them, turns off Egress Control and Direct Translated
  P2P, leaves newer fields as they were, and reads the register back: only
  a field that stuck counts, and one that didn't is a warning. Then the
  crate's `acs::joined` works out who can still reach whom:
  - below a root or switch port without Source Validation and Upstream
    Forwarding on, and below every bridge to conventional PCI: the bridge
    and everything under it;
  - beside a switch port without Source Validation, both redirects and
    forwarding on: everything on the switch's inner bus and under it;
  - functions of one device, unless each has ACS with every redirect it
    supports on. A function with ACS and no redirect fields says it passes
    nothing to its peers, because the ACS specification requires the fields
    of those that do. Root ports that are functions of one device follow
    the same rule and also need Source Validation. A bus below a port with
    ARI forwarding on holds one device.

  So the functions of a chipset device without ACS (QEMU's 1f.0, 1f.2 and
  1f.3) are one group. The boot log lists each group of two or more
  devices, and how many ports have ACS.
  What this does not know: whether a root complex passes requests between
  root ports without ACS that are different devices, or between a root port
  and an integrated device. They count as apart, as the group rule below
  says, but nothing read from the machine shows that they are. The ACS-quirk
  table is not built, so ports that isolate only through vendor registers
  count as not isolating, which makes groups larger, never smaller. Over
  the legacy configuration ports ACS can't be reached, and counts as absent.
  Tested on random trees against a second implementation that follows each
  request up from its device, and on QEMU with two edu devices as functions
  of one device, below a switch, and below two root ports: they share a
  domain in the first two cases and not in the third. QEMU's switch ports
  have no ACS and QEMU doesn't enforce it, so that ports with it on really
  redirect is for the 4a FPGA test.
- **Hotplug ports with no unit, as built (1c).** For every Hot-Plug Capable
  port with a slot that no unit covers, the kernel clears the slot's
  Presence Detect Changed and Data Link Layer State Changed bits at boot and
  checks that what the scan found is still there. The port then remembers a
  change by itself. The kernel looks at the bits before and after a claim
  turns bus mastering on, and whenever the idle loop wakes; a port with
  either set gets its BME cleared and is closed until the next boot, and
  claims below it are refused. Not built: the port's hotplug interrupt. So
  between a swap and the next look, a new device below a port that a claim
  has turned on is not held back; the interrupt comes with hotplug itself.
  A link that drops and comes back by itself also closes the port, which is
  the safe way round. When the kernel resets a device below a port, it will
  have to clear the bits itself.
  External ports: `ExternalFacingPort` and `usb4-host-interface` are
  properties in the AML, and only an interpreter can tell which port has
  one. Until there is one, the kernel searches the DSDT and SSDTs for the
  names. If neither is there, no port is marked in those tables; if one is,
  or there are no ACPI tables, every hotplug-capable port counts as
  external, also one with an internal device, and nothing below them may do
  DMA. That is stricter than the rule below and ends when AML is
  interpreted. What it can't see: a name the AML puts together from parts,
  tables the AML loads, and a Thunderbolt port that the firmware doesn't
  mark, which is treated like any other hotplug port.
  Tested on QEMU with no IOMMU: a device that was there at boot does DMA, is
  pulled out while claimed, and is refused when it is put back; one put into
  an empty port is refused; with a table that names an external port, a
  device there at boot is refused below a hotplug port and works below one
  without hotplug. QEMU doesn't enforce a bridge's BME, so the tests read
  the bit; that a port with it clear stops DMA is for the 4a FPGA test.
- **Fault storms, as built (1c).** The limits are those of the rule below:
  the 101st fault of one requester ID in a second, and the 1,001st of a
  unit. A second starts with the first fault counted in it, so up to 200
  can pass around the end of one. Up to 1,024 IDs are counted at a time;
  past that only the unit's limit holds.
  A storming ID is blocked in the unit whatever it was given, its faults are
  no longer recorded, bus mastering goes off on every function that can
  carry it, and claims of those are refused until the next boot. On Intel
  the context entry gets FPD=1 and stays not present. The specification's
  first edition says the field counts whether or not the entry is present,
  so no empty table is needed; whether later editions still say so could not
  be read, and QEMU 8.2 does it in both modes. On AMD the entry gets SA=1,
  and IG=1 for its interrupts. Not built: FPD in Intel's interrupt entries.
  A device that is stopped sends no messages, and one that ignores its BME
  meets the unit's limit.
  Intel units raise an interrupt for faults. Its handler masks it and wakes
  the idle loop, which reads the records and unmasks it, so there is one
  interrupt for each look. A flooded unit stays masked and is looked at
  every 1 ms until a second has passed under the limit. Not built: AMD's
  event log interrupt. An AMD unit's log, 256 entries, is read when the CPU
  wakes, at least once a second; past 256 faults between two looks it
  overflows, which is counted. There is no Settings page yet; the log names
  the first 8 storming IDs of each unit, with their time and fault count.
  Tested on QEMU with an edu device that forges interrupts: it is stopped at
  the 101st, its DMA is then refused without a record, and the unit is
  flooded and calms down, on Intel in both modes. QEMU's AMD unit records
  nothing, so there the test writes the log itself, and SA and IG have not
  been seen to work.
- **Multi-word entries.** VT-d context entries are 128 bits (legacy) or 256
  bits (scalable), PASID entries 512 bits and AMD-Vi device table entries
  256 bits, and the IOMMU doesn't read
  them single-copy atomically. On Intel, where a not-present entry blocks,
  the core writes an entry with its present bit (P) clear, then the other
  words, then P, and invalidates the entry after; changing a live entry
  first clears P and invalidates. Until that invalidation the entry's other
  words keep their old values, so that a unit which had read P before can't
  pair it with a cleared word. The order rests on the unit reading the word
  with P first, or the entry whole. On AMD-Vi, where V=0 passes DMA
  untranslated, V is never 0 on a live device: each 128-bit half is
  written by the `write_dte_half` shim (`cmpxchg16b` in `asm!`, with a
  written contract; target 3b at 1c and the `core-io` estimate; every other
  IOMMU entry is a `PAtomicU64`, and the models call the shim abstractly);
  the low half first becomes the blocking form
  (V=1, TV=1, Mode=4 with an empty table, IR=IW=0) and the upper half IV=1, IntCtl=00b, then
  INVALIDATE_DEVTAB_ENTRY and COMPLETION_WAIT; then the final upper half,
  then the final low half, each followed by the same invalidation. Every
  live device table entry rewrite (inherited-table takeover, domain
  changes, SA on a fault storm) uses this order. Where Intel ECAP.C=0 the walk is not
  coherent, so every root, context, PASID and page-table write is followed
  by `clflush` of its line and a fence before the invalidation. Both are in
  the shim contracts and the axioms of target 10
  ([verification.md](verification.md)). QEMU reads entries coherently and
  whole, so it can't observe a torn read or a missing `clflush`: those
  properties rest on target 10's model (an adversarial reader of
  half-entries, and a flush model), whose checks must catch the seeded
  bugs "skip the `clflush`" and "write V=0", and on the 4a hardware gate.
  Functional tests (1c gate): QEMU `intel-iommu` and `amd-iommu` rewriting
  live entries while the test-only DMA driver (below) runs DMA; 0 writes
  land outside the domain.
- **Firmware display.** When the GOP framebuffer lies in system RAM, the
  device scanning it out and the bridges on its path keep BME so the screen
  stays on; every function below a kept bridge is named in the exposure and
  counts in the EBS-gap window. A framebuffer in a device BAR needs no
  exception. The core tells the two apart from the BARs' bases alone,
  because finding a BAR's size means moving it, which would blank a screen
  in use: an address belongs to the nearest BAR at or below it if that
  BAR's base is aligned well enough to reach it. If it belongs to none, the
  framebuffer is in RAM and every display controller with BME on keeps it.
  Intel integrated graphics keeps it always: its framebuffer has an address
  in its BAR, but the memory behind it is RAM set aside by the firmware.
  Once the
  IOMMU is live, its domain maps only the framebuffer range, read-only, plus
  its RMRRs. Until then (and always on D2) this is a named exposure,
  "firmware display DMA", in the boot log and on the scorecard.
- **Deny by default, for every requester ID.** Each device gets its own
  domain with nothing mapped; only `DmaBuffer`s and streaming maps appear in
  it. Requester IDs with no device assigned are blocked too, not left open:
  on AMD-Vi all 65,536 device table entries of every segment are written
  with V=1, TV=1, IR=IW=0 and Mode=4 leading to an empty table (every
  access refused, by either alone: Mode=0 would do by the specification, but
  QEMU 10.2.1 let a vfio-user device through with it) and IV=1 with
  interrupts blocked (IntCtl=00b), because an entry with V=0 passes DMA
  untranslated and IV=0 passes interrupts unremapped; on Intel, where a
  not-present root or context entry blocks and faults every request, unused
  root and context entries stay not present (none is ever set to
  pass-through) and every unused interrupt-remapping entry is not present.
  Firmware-reserved regions (RMRR, IVMD) are mapped only for the devices
  that need them, logged, and shown on the scorecard.
- **Requester-ID aliases.** Some devices DMA with a requester ID other than
  their own: devices behind a PCIe-to-PCI or PCI-X bridge (the bridge's
  secondary bus number with devfn 0, or the bridge's own ID), IDs named by
  IVRS alias entries and DMAR PCI sub-hierarchy scopes, phantom functions (Phantom
  Functions Enable is left 0 unless a quirk entry needs it), and parts in the
  quirk table that use another function's ID (for example Marvell
  88SE9xxx SATA controllers). Every alias ID gets a context or device table
  entry pointing at the device's domain and interrupt remapping table, and
  all devices sharing an alias are one IOMMU group. Test (1c gate): QEMU
  edu-style devices behind a `pcie-pci-bridge`, driven by the test DMA
  driver (below), do DMA and MSIs that work, and a sibling behind the same
  bridge is in the same group.
- **What counts as D1.** A machine is DMA tier D1 only if every PCI segment
  is covered by an IOMMU unit (DMAR INCLUDE_PCI_ALL or scopes listing every
  device; IVRS entries for every device), every I/O APIC and HPET is in a
  unit's device scope, interrupt remapping is on, compatibility-format
  interrupts are blocked (on Intel, GCMD.CFI left 0 and GSTS.CFIS checked to
  read 0), x2APIC is used where the CPU has it, and DMA is blocked before
  the kernel takes over by per-buffer firmware pre-boot protection
  (above). A machine missing only that last condition is "D1 with
  pre-loader window" (above). Otherwise it is D2, and the
  boot log, Settings and scorecard name the missing condition.
  Devices an IOMMU unit does cover keep their domains; every other D2 rule
  below applies.
- **ACS.** On every root and downstream port with the ACS capability the
  core enables Source Validation, P2P Request Redirect, P2P Completion
  Redirect, Upstream Forwarding and Translation Blocking, so a device can't
  send a requester ID from outside its port's bus range or reach a peer
  without passing the IOMMU. Ports without the standard capability but with
  vendor registers that do the same (for example Intel PCH root ports) are
  handled through an audited ACS-quirk table: each entry names the part,
  the registers and the isolation they give, and has a test that programs
  the registers on a recorded config-space image and checks the read-back;
  entries for parts in the reference machines are also exercised by the 4a
  FPGA peer-to-peer test.
- **IOMMU groups.** Devices that can't be separated share one domain and
  form one group: functions below a port without ACS (standard or quirk),
  functions of one multi-function device without ACS, and alias sets
  (above). A root-complex integrated endpoint is its own group unless it is
  part of a multi-function device without ACS or shares an alias. The
  domain is reference-counted, one reference per member with a live
  driver. **Viable-group rule:** a domain never holds a tier-3 device
  together with a tier-1 or tier-2 device, because a tier-3 driver could
  program its device to DMA into a sibling's streaming maps, which hold page
  cache and user data. In a mixed group the tier-3 driver is refused, or
  the whole group is given to that one process (its tier-1 and tier-2
  drivers are then not started); the choice and the reason appear in the
  boot log and Settings. Stopping one member unmaps only that member's
  buffers, waits for the invalidation and drops its reference; the domain
  is torn down only when the count reaches zero, so a sibling keeps
  running. External devices that share a group: the approval prompt names
  every device in the group, and approval is refused if the group holds an
  internal device. Tests: QEMU edu-style devices behind a port without
  ACS, driven by the test DMA driver, share one domain and group (1c
  gate); stopping one leaves the other's DMA working, and with one tier-1
  and one tier-3 driver, the tier-3 driver is refused, and given the whole
  group when it is the only driver (4a gate).
- **External ports** (decided by the kernel only). A port is external if
  ACPI gives it the `ExternalFacingPort` property (`_DSD`) or it is part of
  a Thunderbolt or USB4 topology; a device below one is external.
  Slot Capabilities' Hot-Plug Capable bit alone never makes a port
  external, because U.2 bays and many internal root ports set it.
- **ATS (devices sending pre-translated addresses) is off by default** for
  every device, in the device (ATS capability enable 0, core-only) and in
  the IOMMU entry, which blocks translated requests: Intel legacy context
  entry TT=00, scalable-mode context entry DTE=0, AMD device table entry
  I=0. It is turned on only for a named internal device where a
  benchmark shows a need, never for a tier-3 device or an external one. A
  device with ATS on can send translated requests the IOMMU doesn't check,
  and root-complex integrated devices have no ACS Translation Blocking
  above them, so every ATS-enabled device and its firmware are listed in
  the TCB in [threat-model.md](threat-model.md) and on the scorecard. When
  ATS is on, unmap also waits for the device's own translation cache
  invalidation to complete. If that never completes (an Intel Invalidation
  Time-out Error, or an AMD COMPLETION_WAIT not done after
  100 ms), the core clears the queue error so the unit's other
  invalidations proceed, sets the device's entry to blocking, disables its
  ATS, stops the device (below) and leaks its pages until reset. Test (4a
  gate): the FPGA board with ATS enabled never answers a device-TLB
  invalidation; other devices' unmaps complete and its pages are never
  reused.
- **Free only after invalidation.** A page unmapped from a domain is freed
  only after its IOTLB invalidation (and device-TLB invalidation, if ATS is
  on) has completed. Invalidations may be batched for speed, as long as
  freeing waits for the batch; Linux's lazy mode, which frees before the
  flush, is not used. The cost is benchmarked.
- **Fault storms.** IOMMU faults are logged and rate-limited per requester
  ID: past 100 in one second from one assigned device, the core suppresses
  further fault reporting for it (Fault Processing Disable in its context
  and interrupt remapping entries on Intel, SA in its device table entry on
  AMD) and stops its driver (below), which clears BME and empties its
  mappings. An unassigned requester ID past the same limit gets an
  entry that still blocks everything with reporting off (on Intel a context
  entry that is not present, with FPD=1; on AMD SA=1 added to its
  blocking entry). A global cap covers a spoofer cycling through many IDs:
  past 1,000 fault events in one second on one IOMMU unit, the core masks
  that unit's fault interrupt (FECTL.IM on Intel, EventIntEn in the AMD
  control register) and polls its fault recording registers or event log
  every 1 ms, on a CPU not reserved for real-time or audio, until a whole
  second passes under the cap. A hardware log overflow (Intel FSTS.PFO, AMD
  EventOverflow) is logged as one event carrying the number of polls during
  which it was set. Each device and requester ID with reporting off keeps a
  "suppressed since" record (the time and the fault count reached), shown
  in the log and Settings; the hardware records no later faults, so every
  fault is logged, counted in an overflow event, or falls after a
  suppressed-since record.
- **D2** (no IOMMU, or one short of D1; [threat-model.md](threat-model.md)):
  for every device no IOMMU unit covers, `DmaBuffer`s, `DmaPool`s and
  `DescRing`s (including xHCI device contexts and an NVMe Host Memory
  Buffer) are allocated from a dedicated DMA region that never holds other
  kernel data, and only streaming maps are bounced into it, because a ring
  or context the device reads continuously can't be bounced. With the typed
  descriptor rules above, tier-1 and tier-2 driver bugs still can't aim DMA
  at kernel data; a malicious device, or its firmware, can. The panic lock
  (F4 in [features.md](features.md)) zeroes only the free bounce slots and
  completed bounce buffers in this region; rings, device contexts and the
  Host Memory Buffer stay, so the SSD keeps its mapping tables and the
  keyboard keeps working. Test (Phase 5 gate): on a D2 QEMU machine, panic
  lock during NVMe I/O, then unlock typed on a USB keyboard on xHCI; the
  I/O completes intact.
  GPUs follow the same rule: every GPU page-table entry (GPUVM, GTT,
  PPGTT) is built by the GPU core only from a `DmaBuffer`, `Iova` or
  `VramBuffer` handle, never from a raw address (target 13, which covers D2
  machines too), and a GPU without per-process hardware page tables (for
  example Intel before Gen8) gets no acceleration: it is driven as a
  simple framebuffer with llvmpipe.
  On D2 only, from 1c the core keeps BME clear on every external port
  (above), so a tunnelled device can't master even if a firmware
  connection manager opens the tunnel. Below a hotplug-capable port that
  isn't external, devices present at boot may master; once that device is
  removed the port's BME is cleared and stays clear until reboot, so a
  device added after boot is refused (no BME, no driver, reported). On D1
  these rules don't apply: the IOMMU's deny-all default and the approval
  rules below protect memory. Because tier 3 relies on the IOMMU
  alone, DMA-capable devices whose drivers would be tier 3 get an in-kernel
  tier-2 build of their driver instead, marked degraded on the scorecard.
  Wi-Fi and Bluetooth radios that do PCIe DMA stay off until the user
  accepts a named "remote DMA exposure" warning, because radio firmware
  compromised over the air could DMA anywhere; the scorecard then says the
  promise that nobody can read a user's data remotely does not hold on that
  machine. USB-attached radios can't master the bus and need no warning. The
  boot log, Settings and scorecard say "DMA protection: off". Tests: a QEMU
  machine with no IOMMU, with an edu-style device behind a `pcie-root-port`
  with hotplug on, driven by the test DMA driver, does DMA from the D2
  region (1c gate); an edu-style device added with `device_add` under a
  second such port gets no BME and no driver, the same machine boots from
  an NVMe device behind such a port and does I/O through it, and a
  hot-added NVMe device gets no BME and no driver (4a gate).
- **Test (Phase 1c gate):** QEMU machines with an emulated Intel IOMMU (once
  in legacy mode, once with `x-scalable-mode=on`) and an emulated AMD
  IOMMU. The hostile device is our own vfio-user device
  server (permissively licensed, built on libvfio-user), attached to an
  unmodified QEMU at a pinned version used as an external test tool, once
  on the root bus and once behind a root port. The 1c tests that need a
  device the kernel drives use a test-only in-kernel DMA driver for an
  edu-style QEMU device (`DmaBuffer`, polled completion, since there are
  no threads before Phase 2; the core counts its MSIs), built only in test
  images. The hostile device tries DMA reads and writes
  outside its domain, DMA and MSIs while it has no domain at all (an
  unassigned requester ID), forged MSI writes, compatibility-format MSIs and
  a fault storm, and DMAs continuously into boot-services memory from
  firmware through `ExitBootServices` and IOMMU bring-up. Every attempt
  must fault or be dropped and be logged, counted in an overflow event or
  fall after its device's suppressed-since record,
  no write may land after the IOMMU
  is live or the bridge above it has BME clear, none may land in a
  reclaimed page, the boot DMA window must be reported on OVMF without
  pre-boot protection, and the kernel must keep running. QEMU can't model
  a device that ignores its own BME, forge another device's requester ID,
  send PASID prefixes or enforce ACS Source Validation, so those tests are
  in the 4a hardware gate.
- **Across the hand-off, as built.** The quirk `hostile-dma`
  (`bootloader/quirk`) starts that device in the firmware, before Limine, on
  a page of reserved memory, where it writes a rising number about 2,000
  times a second and isn't told to stop. The kernel's test finds that number
  standing still while the device keeps trying, first with its bus mastering
  off and then with only the IOMMU in its way. The page is reserved, not
  boot-services memory, so that the writes of the open window break nothing;
  the device only writes, and only there. OVMF leaves the IOMMU off, and the
  kernel logs how long the boot DMA window was open. A unit the firmware
  left on is only named: what it lets through isn't checked.
- **Hostile device, as built (1c).** `scripts/hostile-device.py` is written
  from QEMU's vfio-user document and not on libvfio-user, whose DMA calls
  take only addresses QEMU mapped. It runs on Ubuntu 26.04's build of QEMU
  10.2.1 (`scripts/fetch-qemu.sh`), on the root bus and behind a root port;
  the attacks are in `kernel/src/iommu/hostile.rs`. QEMU's limits: a message
  written by hand carries no requester ID, so on Intel only entries no one
  has are tried that way, the rest through the MSI capability; the AMD unit
  applies its tables only with `dma-remap=on`, records no page address and
  no refused message, still records a source with SA=1, and takes a device
  behind a port for 00:00.0, so there it gets no domain. Not built yet: DMA
  from firmware through `ExitBootServices` and IOMMU bring-up.
- **Hardware test and audit (Phase 4a gate):** from a PCILeech-class FPGA
  board in a D1 reference machine with firmware pre-boot protection: the
  1c attacks, a device that ignores its own BME, requester-ID spoofing
  through an ACS port, spoofing that cycles through all 65,536 requester IDs
  (the global fault cap holds and the kernel keeps running), translated
  requests from a device with ATS off, PASID-prefixed requests, page
  requests, MSIs that borrow another device's interrupt handle, peer-to-peer
  requests through each ACS-quirk port in the machine, and the same DMA
  across the firmware-to-kernel hand-off. The outside audit of the IOMMU,
  DMA and driver boundary code is also in Phase 4a's done-when. Optimal
  Boot's pre-boot order is tested with the same board in the same machine
  when the loader lands (Phase 4b; pre-boot protection, above).

## The console, as built (1d)

What the kernel prints goes to the serial port and to the screen. The logic
is `crates/console`, safe Rust with no hardware access; the kernel's part
(`kernel/src/console.rs`) holds the lock and writes the bytes.

- **Font.** Drawn for Optimal, 95 characters and a mark for all others, in
  `crates/console/src/font.txt`, which is read at compile time. A device's or
  the firmware's string can't do anything on the screen: there are no escape
  sequences, and what is no character of the font shows as the mark.
- **Framebuffer.** The one the bootloader reports first, at 15, 16, 24 or 32
  bits a pixel. Its size, pitch and colour fields are checked, and one that
  makes no sense is refused with a warning. With several monitors only the
  first gets text. The kernel changes no display mode; that is Phase 7. The
  framebuffer is never read, as that is very slow through a write-combining
  mapping; a copy of the text says what is on the screen.
- **Size.** Glyphs are 8 by 16 pixels, and twice or three times as big and
  so on as soon as 100 columns and 45 rows of them fit.
- **Boot log.** What is printed before there is a heap is kept (4 KiB) and
  shown first. Every line is drawn when it is printed, never later, so after a
  hang the last line on the screen is the last one printed. When the
  screen is full the text goes up by a quarter of it, not by a line, because
  redrawing a 4K screen for every line would cost more than the rest of the
  boot. The lock, with interrupts off, is held for one row of text at a
  time.
- **Crash reports.** They have a page of their own, in white on red from the
  top of the screen down, over the log, whose end stays visible below if
  there is room. A report never scrolls: the first lines say what happened. If
  it is too long the last row says that the rest is on the serial port only.
  It shares no lock and no state with the log and allocates nothing, so a
  crash inside the log's code, or in the heap, is still shown; so is one
  before the kernel has its own page tables. A crash while drawing a report
  is on the serial port only.
- **Not yet.** The persistent crash log and the reboot after a crash
  ([core.md](core.md), "Panic policy") come with later phases. Panics with
  more than one CPU running, where the others have to stop first, come with
  Phase 2.
- **Test.** `scripts/screen-test.sh` takes pictures of the screen in QEMU,
  reads the text in them and compares every row with the serial port. How
  long a line takes on real hardware is not measured yet.

## The message interface (tiers 2 and 3)

The isolation layer is itself attack surface: if the boundary is complicated,
the boundary is where the bugs go. The design rule is **small,
one-directional, fuzzed and bounded-checked** (target 9, B/T at 4a: its evidence
is Kani harnesses over the ring code, with no loom model, and its
effective level is T because it rests on the tested-only shims, target
3b, in [verification.md](verification.md)).

- Each driver gets a pair of single-producer, single-consumer rings
  (requests in, completions out) in memory shared with the kernel, in the
  same spirit as virtio queues and io_uring. There is no general IPC and no
  shared kernel objects.
- Fixed-size descriptors, a small fixed set of message types per device
  class (block, network, input, audio, display, and so on).
- The kernel copies each descriptor out once, then validates the copy (no
  double fetch).
- Indices from the driver are bounds-checked; a bad index stops the driver.
- Data buffers are referred to by handle (an index into buffers the kernel
  granted), never by address.
- Interrupts arrive as a ring event (tier 2) or an eventfd-style notification
  (tier 3).
- **Cost is measured:** per-I/O latency and throughput for the same device in
  tier 1, 2 and 3, against Linux, are on the scorecard.
- Every ring entry point is fuzzed continuously with hostile drivers from
  Phase 4a; the ring validation is target 9, checked at B/T from 4a.
- Linux's VFIO and UIO interfaces are **not** offered to apps (they would
  bypass this layer). Tier-3 drivers use Optimal's own interface.

## Resource budgets

Every component in tiers 1 to 3 is charged against budgets set when it loads:

- **Memory:** a cap on heap and pinned pages, allocated from a per-component
  arena. Allocations past the cap fail; the kernel's allocation APIs are
  fallible, so this is an error the driver handles, not an abort.
- **CPU:** fair-class handler threads are scheduled under a fair-share
  group per driver, so an over-budget driver is slowed, not stopped
  mid-operation ([scheduler.md](scheduler.md)). Real-time handler threads
  (audio, input) are charged against a per-driver real-time bandwidth cap,
  default 5% of one CPU per 100 ms, so a runaway one can't use the whole
  real-time budget. Storage, network and GPU drivers get class-sized shares
  set from measurements at line rate and published; everything else
  defaults to 5% of one CPU sustained over 100 ms, with bursts allowed.
- **Interrupt storms:** limits are per device class, set from measurements
  of the highest legitimate rate (an NVMe or NIC MSI-X vector legitimately
  takes several hundred thousand per second), detected over 10 ms windows.
  A line over its limit is masked and reported: by its per-vector mask bit
  (MSI-X, or MSI with per-vector masking); for MSI without it, by marking
  its interrupt-remapping entry not present with Fault Processing Disable
  set, or where there is no remapping by clearing MSI Enable and setting
  Interrupt Disable in the command register. Timer, audio and input lines
  are rate-limited to their limit instead of masked, so a faulty touchpad
  can't storm forever and audio isn't cut off.
- **Locks:** tier-2 and tier-3 code can't hold core spinlocks at all.

Charging and releasing budgets is target 7, at B/T from 4a for these driver
budgets, the real-time cap included.

## Faults, stopping and restarting

| Fault | Detection | Handling |
|---|---|---|
| Panic or stack overflow (tier 2) | the panic handler or the double-fault handler sees a tier-2 thread outside core code ([core.md](core.md)) | poison, stop, restart (below) |
| Panic (tier 3) | process exits | stop, restart |
| Device hang | a command the driver handed to the device has no completion within its device class's timeout (storage 30 s, matching Linux's I/O timeout, so spinning-up disks aren't killed; network 5 s; input and audio 1 s) | the driver's own controller reset, in every tier (below); stop, restart (tier 2 and 3) or device stopped and reported (tier 1) if three resets in a row fail |
| Driver loop or hang | per-component watchdog: requests waiting on its ring that the driver hasn't taken for longer than the class timeout, or a driver thread running for 1 s without taking or completing a request | stop, restart (tier 2 and 3); crash report (tier 1) |
| CPU stuck | NMI watchdog: a CPU with interrupts off for 10 ms anywhere in the kernel, or a tier-2 thread with preemption off for 10 ms. SMI time is excluded: a window in which `MSR_SMI_COUNT` advanced isn't counted, and on CPUs without that counter two consecutive windows are needed. In a VM (CPUID hypervisor bit set) the watchdog only reports, because the host can stall a vCPU; the CI fault-injection boots below force it to act (`nmi_watchdog=act`) on vCPUs pinned to dedicated host CPUs | a stop event for the tier-2 component (parked on core exit, below); otherwise a crash report, as for a tier-2 core call that still hasn't returned 1 s later |
| Out of memory | allocation fails | the driver handles the error; repeated failure is reported |
| Interrupt storm | per-class limit above | mask or rate-limit, report, then stop and restart if it continues |
| IOMMU fault storm | over 100 faults in one second from one requester ID, or 1,000 on one unit (IOMMU section) | suppress fault reporting, clear BME, stop, restart; for unassigned IDs a blocking entry with reporting off; past the unit cap, mask and poll |
| Device error or removal | AER/DPC interrupt, or where firmware kept those (`_OSC`), a GHES error record or an EDR notification; a machine check attributed to a device; confirmed all-ones reads; hotplug event | stop, then restart if the device is still there ("Hotplug, errors and external devices") |

**Stopping a driver**, in this order:

1. Stop accepting new requests.
2. Park its threads. A thread that isn't running is taken off the run
   queues. A running thread gets a forced-preemption IPI: if its core-call
   depth count ([core.md](core.md)) is 0 it is parked at the interrupt
   return; otherwise a park-on-core-exit flag is set and it is parked when
   its outermost core call returns. Core calls a tier-2 thread can make are
   bounded: none waits on driver-controlled state without a timeout. A
   parked thread is never resumed (a thread stuck in a loop can't be
   cancelled from inside safe code); its stack is freed with its arena, and
   no core lock is held by it, because it never parks inside the core.
3. Clear Bus Master Enable on the device and on the bridge or root port
   above it when every other device below that bridge is stopped (a device
   can ignore its own bit; on a root-complex integrated device the IOMMU
   domain is what stops it, step 5), then poll the device's Transactions
   Pending bit (bounded, 100 ms) so no DMA is in flight.
4. Reset, taking the first method the device supports: a device-specific
   reset from the quirk table, FLR, Advanced Features FLR, D3hot to D0 if
   the device's No_Soft_Reset bit is clear, and a slot or secondary bus
   reset only when every function below that bridge is stopped. Then wait
   100 ms and poll the Vendor ID with CRS Software Visibility until the
   device answers, up to 60 s (Linux's limit). A device with no working
   method stays off, BME clear and no domain, until reboot, and is reported.
5. Unmap all of its buffers from its IOMMU domain and wait for the
   invalidation to complete; drop its reference on the domain, which is
   torn down at zero (IOMMU groups, above).
6. Unmap its MMIO with a TLB shootdown.
7. Hand its in-flight requests back to the subsystem above (for storage, the
   block layer keeps and resubmits them to the new instance, see
   [storage.md](storage.md); they fail with `EIO` only if three restarts in a
   row fail).
8. Revoke all of its handles, poison its sleeping locks, free its arena.

Only then can a new instance start. Because the core holds every resource a
driver uses in a per-component handle table, nothing is left dangling.

**Stopping part of a split driver.** When one PCI function is driven by
components of different tiers (the GPU's tier-1 core and tier-2 display and
power part), stopping the lower-trust component must not touch the
function, because BME, FLR and the domain belong to the tier-1 core. The
sub-function stop is: stop accepting its requests; revoke its register-range
accessor and its core-only operations (so it can't reach a register or
address message after this point); park its threads as in step 2; hand its
pending operations back to the tier-1 core, which completes them with an
error; revoke its handles and free its arena. The new instance then re-runs
display and power initialisation through the same accessor, with no FLR and
no change to the domain, so GPU contexts and the core's mappings survive.
Only if that re-initialisation fails, or the display engine doesn't come
back within 2 s, is it escalated to the adapter reset in "GPUs" below. Test
(Phase 8 gate): the tier-2 display part is made to panic while a Vulkan app
renders; the app keeps running without a device-lost error and the display
comes back.

Tier-1 drivers can't be restarted this way (a panic there is a kernel crash),
which is why tier 1 is small and gets the hardest testing. A hung device is
not a driver bug, though, so it never crashes the kernel: every storage
driver has its own controller reset path. NVMe first sends Abort for the
timed-out command; if the Abort times out too, it sets CC.EN=0, waits for
CSTS.RDY=0 (bounded by CAP.TO), rebuilds its queues and re-enables. AHCI
issues a COMRESET on the port (PxSCTL.DET=1), and resets the HBA (GHC.HR)
if the port doesn't recover. After a controller reset (CC.EN=0, COMRESET or
HBA reset), which can drop the volatile cache, the block layer first
replays the replay log and flushes it, and only then resubmits the
in-flight requests, as after a restart ([storage.md](storage.md)). After
an Abort-only recovery (the controller was never disabled), only the
aborted command is resent. If three resets in a row fail, the device is stopped as above with its
driver left unrestarted, its requests fail with `EIO`, and it is reported.
Test (Phase 4a gate): an emulated NVMe and AHCI device (the vfio-user device
server) stops completing commands under load; the kernel must not crash,
I/O must resume after the reset, and the crash oracle in
[storage.md](storage.md) must hold.

**Tests:** CI injects each fault (panic, stack overflow, endless loop at
core depth 0, a loop that repeatedly calls into the core, preemption held off
for 10 ms inside a core call, interrupt storm, allocation failure, surprise
removal with `device_del` under load) into every tier-2 and tier-3 driver. Each must be contained, including
on an emulated device with no FLR and one whose reset never completes. For
storage (virtio-blk from Phase 4a), I/O must resume within 500 ms of restart,
and the crash oracle in [storage.md](storage.md) must hold: every fsync'd byte
present, no error reported to applications for requests that were resubmitted
successfully. The
"kill a driver mid-I/O" test runs 10,000 times per night with no leak or hang.

## Hotplug, errors and external devices

- PCIe native hotplug and ACPI hotplug: devices can appear and disappear at
  runtime; domains and handles are created and destroyed dynamically.
- **Who owns errors and hotplug (`_OSC`).** On every host bridge the core
  evaluates `_OSC` declaring support for ASPM, MSI, segments, extended
  config space and Error Disconnect Recover (EDR), and requesting control
  of native PCIe hotplug, SHPC hotplug, PME, AER, the PCIe capability
  structure, LTR and DPC. Each control granted is handled natively: AER and
  DPC interrupts stop the affected drivers as above, and hotplug runs from
  the slot's interrupts. Each control refused stays with the firmware, and
  the core uses the firmware's path instead:
  - **Errors (AER refused):** the core consumes APEI. It parses HEST, and
    for every GHES error source waits for its notification (SCI, GPIO, NMI,
    or polling at the interval HEST gives), reads the Generic Error Status
    Block, acknowledges it, and decodes CPER PCIe sections; the device named
    by segment, bus, device and function has its driver stopped (and the
    devices below the port, for an uncorrectable fatal error), then
    restarted if it is still there.
  - **Containment (DPC refused):** the firmware runs DPC and sends Notify
    0x0F on the port's ACPI object. The core stops the drivers below the
    port, evaluates the EDR `_DSM` Locate function (0x0D) to find the port
    that contained the error, reports the result with `_OST` (0x80 recovered,
    0x81 failed), and restarts the drivers if the link comes back.
  - **Hotplug refused:** ACPI hotplug through Notify Bus Check, Device
    Check and Eject Request on the slot's object; `_EJ0` is evaluated only
    after the drivers below are stopped.
  - **Machine checks from PCIe errors.** Some platforms turn a completion
    timeout or poisoned completion into a machine check instead of all-ones
    data. The `MmioRegion` and ECAM read instructions have exception-table
    fixups, so a recoverable machine check (MCG_STATUS.RIPV=1 or EIPV=1 at
    that instruction) taken on one returns "device gone" to the driver and
    the device is stopped as for a removal; a recoverable machine check
    whose address (MCi_ADDR) falls in a device's BAR, or that a GHES record
    attributes to a device, stops that device; any other uncorrected machine
    check is a kernel crash with a crash report.
  - The boot log and Settings list which controls the firmware kept. Test
    (Phase 4a gate): QEMU with a patched DSDT whose `_OSC` refuses AER, DPC
    and native hotplug, a polled GHES source whose status block lives in a
    BAR of the vfio-user device server (which writes CPER PCIe records), an
    EDR notification raised by the patched DSDT, and ACPI hotplug with
    `device_add`/`device_del`; each event stops the named device's driver,
    and only that one.
- **A PCIe device added after boot** below any hotplug-capable port
  (OCuLink, ExpressCard, SD Express and U.2 bays included, external or not)
  is in the prompt floor ("Who is asked" below): on D1 it gets no DMA
  mapping, no MSI and no driver until approved, and while the screen is
  locked it is refused (no mapping, no driver, reset, reported); on D2 the
  port's BME rule above refuses it. Test (Phase 6 gate, at "Almost never"):
  QEMU `device_add` of an NVMe device under a hotplug `pcie-root-port` not
  marked external prompts, and while locked gets no mapping and no driver.
- **External PCIe (Thunderbolt, USB4) needs user approval** per device
  before its tunnel is opened, at every prompt level (the floor), enforced
  from Phase 6 by our own connection manager or, on controllers whose
  firmware runs the connection manager (ICM, such as Thunderbolt 3 before
  Ice Lake), by our ICM driver. The ICM security level is a firmware setting
  the OS can only read, so the ICM driver reads it and never sets it: at
  "user" or "secure" it sends the approve message only after the user
  approves (with the challenge-response key at "secure"). At any other
  level, or before Phase 6, the firmware opens tunnels by itself, and the
  fallback protects memory: on D1 the IOMMU's deny-all default (the new
  device gets no DMA mapping and no driver until approved, and is reset if
  refused); on D2, BME stays clear on external ports from 1c (IOMMU
  section), so tunnels are refused. That level is named on the scorecard
  ("Thunderbolt: firmware security level none"). Test (Phase 6 gate, at
  "Almost never"): on a reference machine with a software-managed USB4
  port and one with an ICM controller, a Thunderbolt NVMe enclosure
  prompts, gets no tunnel (or no approve message) and no DMA mapping until
  approved, none while the screen is locked, and with the ICM level set to "none" in firmware it gets no
  mapping and no driver and the scorecard note appears.

## Device authorization (USB, Thunderbolt and Bluetooth), from Phase 6

Every new USB device, Thunderbolt tunnel and Bluetooth device is held until
approved; nothing it presents reaches a driver first. The HID rules here are
the one definition; [threat-model.md](threat-model.md) and
[capabilities.md](capabilities.md) refer to them.

- **Identity.** Authorization is per USB interface. An interface's identity
  is the device's vendor ID, product ID and serial-number string (or, for a
  non-HID device without one, its port path from the root hub), the
  interface number, and its class, subclass and protocol. Every HID
  device's identity is its vendor and product IDs, its serial (if any), a
  SHA-256 hash of its configuration and report descriptors, and its port
  path, always: a HID device moved to another port, or behind another dock,
  asks again. The class used for every
  decision is the class of the driver that would bind, so a vendor-specific
  interface a network driver claims counts as network. A known identity
  (approved before, remembered in the TCB settings store) needs no new
  prompt. A device whose vendor, product and serial match a known device
  but whose interface classes differ is new, and is "suspicious" (below).
  Device identities can be copied, so a remembered identity never relaxes
  the IOMMU or any other check. Residual, on the scorecard: a device that
  copies a known keyboard's IDs, serial and descriptors and is plugged into
  its port is accepted without a code (for a keyboard with no serial the
  IDs and descriptors are enough).
- **Held until approved.** The xHCI hub logic (tier 1) addresses a new
  device and reads its device, configuration and string descriptors with a
  parser fuzzed to the thresholds, then selects a configuration but
  configures endpoints (xHCI Configure Endpoint) only for authorized
  interfaces, so an unauthorized interface moves no data and no class
  driver sees it.
- **Who is asked.** The prompt comes on the trusted path ([threat-model.md](threat-model.md))
  and follows the user's prompt level ("Always ask", "Only when suspicious",
  the default, or "Almost never"; [capabilities.md](capabilities.md)):
  - **The HID floor.** A HID interface whose report descriptor has
    keyboard or keypad usages (usage page 0x07) or system-control usages
    (Generic Desktop 0x80 to 0x8F) always prompts, at every level (the
    non-negotiable floor), and its key events are accepted only after it
    also passes the typed-code confirmation; until then the kernel's input
    layer drops every key event tagged with that device.
  - Other HID interfaces (mice, touchpads, gamepads, consumer-control-only
    devices such as headset buttons, FIDO keys) are on the suspicious list:
    they prompt at "Only when suspicious" and "Always ask" and bind
    silently at "Almost never", except pointer-only and gamepad interfaces,
    which prompt only at "Always ask". They are never trusted for prompt
    answers or the secure-attention key, and their file-chooser picks,
    cross-identity drops and pastes count as the user's own action only
    once the device is confirmed (a new pointer by a click on a shown
    target; [threat-model.md](threat-model.md)).
  - **Event classes.** An in-kernel classifier parses each HID report
    descriptor (the target 15 parser, fuzzed to the thresholds) and stamps
    the device with its allowed event set, which also decides floor
    membership. The input layer drops every keyboard-range keycode from a
    device outside the floor, and limits a consumer-page (0x0C) device to a
    media and volume allow-list (no AC Paste, AC Send or AL launch usages),
    whatever its tier-3 HID process emits. Test (Phase 6 gate): a
    compromised mouse process emits KEY_A and Enter into a focused
    terminal, and nothing arrives.
  - **2.4 GHz receivers** (a list of receiver vendor and product IDs, such
    as Logitech Unifying and Bolt, plus any device whose report descriptor
    holds more than one keyboard collection) are radios and are treated
    like Bluetooth: in the floor, never trusted for prompts or the
    secure-attention key unless the user opts the receiver in by name,
    a typed code for each newly paired sub-device where the receiver
    reports pairing (HID++ connection notifications), and never handed to
    an app as `hidraw` (which could pair a new keyboard). Residual, on the
    scorecard: an opted-in receiver that doesn't report pairing, or
    over-the-air injection into its link, is trusted as the receiver is.
  - A PCIe device or tunnel added after boot below any hotplug-capable port
    is in the floor, including the lock-time refusal ("Hotplug, errors and
    external devices" above).
  - New storage and network interfaces, and any device presenting different
    classes than last time, prompt at "Only when suspicious" and "Always
    ask"; at "Almost never" they bind silently.
  - Every other new interface (audio, video, printer, serial and the rest)
    prompts only at "Always ask"; otherwise it binds silently.
  - Every silent binding is logged and shown in Settings, where it can be
    revoked (the driver is stopped and the identity forgotten).
  - The optional camera and microphone kill switches deauthorize the
    sensor's interfaces here and stop their drivers, keeping the identity;
    on DSP audio machines the microphone kill stops every DSP capture
    pipeline and refuses new ones (F1 in [features.md](features.md)). The USB portal never gives an app
    raw access to an audio (class 0x01) or video (class 0x0E) interface;
    those go through PipeWire, where F1's indicators apply
    ([capabilities.md](capabilities.md)).
- **Before Phase 6** there is no device authorization, so the prompt
  terminal and the secure-attention key accept USB input only from the port
  path and device (vendor and product IDs, serial) that typed the unlock
  passphrase this boot. When the PIN was typed through the loader's
  `ConIn` (B1), the loader records the EFI device path behind `ConIn` and
  hands it over, and the kernel's reader trusts that device; if no path is
  known, the reader asks for a typed code shown on screen after hand-over.
  An unencrypted install uses the keyboard that types the login password.
  Test (Phase 5 gate): a QEMU `usb-kbd` hot-added after unlock can neither
  open nor answer a prompt, also on a B1 swtpm boot.
- **Before unlock and on resume.** Until the volume is unlocked the
  settings store holding known identities can't be read, so the in-kernel
  keyboard paths (PS/2, USB boot protocol, I2C-HID) accept any keyboard, and
  only into the passphrase or PIN prompt, where a guessing device is
  limited by the KDF and the TPM's lockout ([storage.md](storage.md)).
  After unlock, every USB or Bluetooth device that isn't known goes through
  the rules above, including one that typed the passphrase. Keyboards used
  during installation are recorded as known. PS/2 and internal I2C-HID
  keyboards are internal and need no approval. On resume from suspend the
  known identities are in memory, so only known keyboards present before
  suspend type the PIN ([boot.md](boot.md)); a device attached during
  suspend is held. A keyboard counts as present before suspend if its port
  path, vendor and product IDs, serial and descriptor hash match after
  re-enumeration, so an xHCI controller that lost power in S3 or a
  re-enumerated dock still types the PIN. Test (Phase 10 gate): an xHCI
  reset across S3, and the keyboard types the PIN.
- **Safe mode** (F13 in [features.md](features.md)) runs the polled
  boot-protocol reader, which has no hub authorization, so after unlock it
  accepts only known keyboards and the one that typed the unlock
  passphrase this boot. Test (Phase 12 gate): a BadUSB keyboard plugged in
  during safe mode types nothing.
- **While the screen is locked**, all USB and Thunderbolt ports refuse new
  devices; devices attached before locking keep working. A device attached
  while locked has its descriptors read but binds nothing: unknown
  interfaces and known storage, network and other interfaces wait until
  unlock (then the rules above apply); a known HID interface binds, but its
  events go only to the lock screen until unlock, so a replugged keyboard
  can still unlock the session, and the unlock screen then says "a keyboard
  was reconnected while locked". The lock-screen PIN is checked through a
  DA-protected TPM object and needs the passphrase after exactly 10
  failures (no TPM: the lock screen takes the passphrase, with persistent
  exponential back-off on disk); against a scripted USB guesser the 11th
  guess is refused and failedTries rises by exactly 10 (Phase 6 test in
  [threat-model.md](threat-model.md)).
  The connection manager opens no new tunnel and the ICM driver sends no
  approve message while locked.
- **Bluetooth** stays off (the transport keeps the controller in reset and
  sends it no commands) until the user starts pairing from Settings on the
  trusted path, and goes off again when nothing is paired. Link keys are held
  by the tier-2 transport, never by the tier-3 stack: the transport answers
  HCI Link Key Request events from its own store and removes HCI Link Key
  Notification events from the stream before the stack sees them, and it
  stores a key only for a device the user approved. A new Bluetooth HID
  device follows the USB HID rule (prompt and typed code). Input from
  Bluetooth is accepted only for paired HID devices: the transport feeds a
  per-device HID process directly with the data of an ACL connection that
  the controller reports encrypted (HCI Encryption Change) with that
  device's stored key, routing by the 4-byte L2CAP basic header (the HID
  control and interrupt channels, and for Bluetooth LE the ATT
  notifications on the HID report handles the stack registered); that
  routing is its only frame parsing. Nothing the stack itself emits is ever
  input. The residual (a stack compromised over the air can still read and
  forge its own non-HID traffic, such as audio) is on the scorecard.
- **Tests (Phase 6 gate):** QEMU `usb-kbd` added with `device_add` and
  typing at once (BadUSB) has no key accepted before approval and the
  typed code, and prompts at "Almost never"; a composite storage-plus-HID
  device gets its HID interface held; `usb-net` (a rogue network adapter)
  gets no driver until approved at "Only when suspicious"; a known
  `usb-storage` identity re-presented with an added HID interface is
  treated as new; `usb-storage` attached while locked gets no binding and no
  mount until unlock and approval; a known keyboard replugged while locked
  types only into the lock screen and the unlock screen shows the
  reconnect warning; a remembered keyboard moved to a different port needs
  the typed code again; at "Almost never" a new mouse, a headset (consumer
  control only) and a gamepad bind without a prompt and none can answer a
  prompt or send the secure-attention key; a receiver on the list, and a
  device with two keyboard collections, can't answer a prompt until opted
  in, its `hidraw` node is never granted, and a newly paired sub-device
  needs its own code; the same keyboard, receiver and storage cases on a
  reference machine with a programmable USB board running a
  keystroke-injection script and a Logitech Bolt receiver; a test build of
  the Bluetooth stack that forges HID reports and replays a pairing injects
  keys into a focused terminal and no key arrives. The typical-day prompt
  script is the one in [benchmarks.md](benchmarks.md).

## Power management in the interface from day one

Every driver implements `suspend`, `resume` and `reset` from the first
version of the interface (Phase 4a), even before system suspend exists, and
they are exercised in CI (driver-level suspend/resume cycles in QEMU). Device
power states (D0 to D3cold) and runtime power management use these. Phase 10
then adds system suspend without rewriting drivers.

**S3 resume and DMA.** In S3 the IOMMU loses its state, while the
firmware's S3 boot script restores devices, Bus Master Enable included,
before the kernel runs. So the waking vector, before it re-enables any
device or interrupt, first re-arms the IOMMU from the kernel's tables
(root or device table, interrupt remapping, the same checks as at boot),
which also stops root-complex integrated devices, then clears BME on every
bridge and root port and restores it per device as drivers resume. Firmware
that protects its S3 path keeps DMA protection on from wake to the waking
vector (EDK2's VT-d PEI drivers, for example, enable PMRs or translation on
the S3 path); the waking vector reads it (Intel GSTS.TES or PMEN.PRS, AMD
IommuEn) before re-arming. Where it was off, a device could master between
wake and the waking vector, and the boot log, Settings and the scorecard
name an "S3 resume DMA window". Test (Phase 10 gate): the FPGA
board, attached during suspend, DMAs continuously across resume; no write
lands after the waking vector starts, and none before it on firmware that
protects its boot script.

## Out-of-band management

A provisioned Intel vPro machine (AMT) offers remote keyboard, video and
mouse and IDE redirection over the shared NIC, and sends its own traffic,
below every rule in this design. The tier-3 MEI/HECI client (Phase 6)
reads only the AMT provisioning state; it never changes it. When AMT is
provisioned, "out-of-band remote management: on" is shown at install, in
Settings and on the scorecard, and in F6's limits
([features.md](features.md)); the promise that nothing on the network can
reach the machine is stated as not holding there. Test (Phase 6 gate, on a
vPro reference machine): provisioned and unprovisioned states are reported
correctly, and the client sends no command other than the state query.


## ACPI's bytecode (AML)

Interrupt routing for legacy interrupts (`_PRT`), the `_PIC` and `_OSC`
handshakes, hotplug, power buttons, the embedded controller and sleep all need
AML evaluation, not just table parsing. The AML interpreter is written in safe
Rust, because firmware bytecode is untrusted input.

- **Hosting.** In Phase 1 it runs on the boot thread, called by the core,
  with an operation budget per evaluation (a looping method is stopped and
  logged). From Phase 2 it has its own budgeted thread; from Phase 4a it runs
  under the tier-2 framework.
- **Confinement.** AML declares its own operation regions at run time, so
  "only declared regions" would restrict nothing. Instead every access goes
  through the core, which refuses: system memory regions overlapping RAM in
  the firmware memory map or any core-owned range (IOMMU, APIC, HPET, TPM,
  MSI-X tables, device BARs assigned to drivers); I/O ports owned by drivers
  and the PCI config ports `0xCF8` and `0xCFC`. A SystemMemory access that
  overlaps any MCFG (ECAM) range is decoded into segment, bus, device,
  function and offset and goes through the same PCI config filter as a
  PCI_Config access. That filter refuses writes to every register on the
  core-only list ("Config space" above: BARs and the ROM BAR, the command
  register's BME and decode bits, type-1 bus numbers and windows, MSI and
  MSI-X, ACS, Device Control and Device Control 2, ATS, PRI, PASID and
  SR-IOV, the ACS-quirk vendor registers, VTBAR and the AMD IOMMU
  capability base) of **every** function, bridges, host bridges and
  unassigned ports included, not only assigned devices; other command
  register bits pass, so `_ON`/`_OFF` power methods work. Every refusal is
  logged. Test (1c gate, rerun at 4a under the tier-2 framework): a hostile
  DSDT tries each item on the list, through PCI_Config and through ECAM in
  a SystemMemory region, including setting BME on a hotplug-capable port
  and on an unassigned bridge, renumbering a bridge's secondary bus and
  moving VTBAR, and a DSDT `_OFF` method that writes other command bits
  still works.
- **Faults.** AML state can't safely be rebuilt (re-running `_INI` methods
  changes hardware), so a fault doesn't restart the interpreter: the kernel
  enters a reported "ACPI events disabled" mode (no hotplug, power button or
  lid events; MSI-routed devices keep working). Before Phase 4a, an AML panic
  is a kernel crash.
- **Testing.** Fuzzed against a corpus of DSDT and SSDT tables dumped from at
  least 50 real machines. MSI and MSI-X are always preferred, so legacy
  interrupt routing is a fallback.

## Device-side fuzzing

The threat model includes malicious devices, so drivers are fuzzed from the
device's side: an emulated device (in QEMU or a host test harness) returns
fuzzed register values, DMA contents, descriptors, completion entries and USB
descriptors. Coverage is tracked per driver. Every in-kernel driver that
faces a device must reach the promotion thresholds before its phase closes;
tier-3 drivers must run 24 hours with no open crash.

## Firmware for devices

Many devices need vendor firmware (GPUs, Wi-Fi, some NICs, CPU microcode).
These are redistributable vendor binaries, treated as data: each is listed
with its licence and hash in the tree, loaded only by the core or the driver
that needs it, checked against its hash, and where the device supports it,
signature-checked by the device. They are allowed under the firmware policy
in the roadmap's licence section; no firmware runs on the CPU except
microcode.

## GPUs

A full GPU driver is huge (Linux's AMD driver is millions of lines), needs
hundreds of driver-specific ioctls for Mesa, and hangs routinely. It is split:

- **GPU core (tier 1):** command submission, the GPU's own page tables
  (GPUVM) with one GPU address space per process, buffer objects, dma-buf and
  sync objects, engine reset, and firmware loading (each firmware file
  hash-checked by the core before the GPU's microcontrollers get it). This
  is the part that decides which process can read which buffer, so it is
  kept small (at most 30,000 lines per vendor, generated register headers
  excluded, reported on the scorecard), must meet the promotion thresholds
  (it parses untrusted command streams), and its reset paths never panic.
  It is target 13 (B/T at 8), on D1 and D2 machines alike: every GPU
  page-table entry is built from a `DmaBuffer` or `Iova` handle for system
  memory, or a `VramBuffer` handle for VRAM (D2 bullet in the IOMMU
  section). A `VramBuffer` is the GPU core's handle for a VRAM range it
  allocated to one buffer object, with offset and length checked like an
  `Iova`.
- **Buffers are cleared before first mapping.** VRAM is outside the frame
  allocator, so nothing else zeroes it. Every VRAM and GTT buffer object,
  including memory reused after a context kill or an adapter reset, is
  cleared by the GPU's own copy or clear engine (AMD SDMA, Intel blitter or
  the vendor's equivalent) before it is first mapped into any GPU address
  space or CPU mapping; the mapping waits on the clear's fence. GTT objects
  backed by system memory come from the frame allocator already zeroed.
  The clear's cost (allocation latency and throughput per buffer size) is
  benchmarked and on the scorecard. The panic lock (F4 in
  [features.md](features.md)) clears VRAM the same way, by copy engine in
  power-off mode.
- **Display and power programming (tier 2):** display engine programming
  and power and clock sequencing run under the tier-2 framework, and a fault
  in this part uses the sub-function stop ("Stopping part of a split
  driver" above), not an FLR. Their
  register access goes through an accessor that checks every offset against
  a per-ASIC list of display and power register ranges, because GPU
  registers aren't split at page granularity and the page-table base and
  command-submission registers must stay with the GPU core. Every register
  or firmware message that carries a memory address is left out of those
  ranges and is a core-only operation taking a buffer handle: plane surface
  addresses, cursor addresses, gamma and degamma LUT addresses, and on AMD
  the SMU messages that pass a DRAM address (driver table, tool table and
  similar), each listed per ASIC with the other ranges. Otherwise the tier-2
  part could scan out, or have the SMU read or write, any memory. Test
  (Phase 8 gate): a hostile tier-2 display build writes every address
  register and SMU address message directly, and every attempt is refused
  and logged.
- **GPU management (tier 3):** modesetting policy, power and clock policy,
  display detection. It gets **no register access**; it calls typed
  operations ("set this mode", "set this clock level"), which the tier-2
  part validates and performs.
- **GPU firmware is in the TCB.** The GPU's microcontrollers (Intel GuC,
  AMD MES, PSP and SMU) schedule contexts and handle GPU security, so a
  firmware bug can break buffer isolation within the GPU. They are in the
  TCB list in [threat-model.md](threat-model.md), each blob pinned by
  SHA-256 with its version in the firmware ledger; the IOMMU still confines
  them to the GPU's domain.
- **Isolation test (Phase 8 gate):** a process tries to read another
  process's GPU buffers through every path (submitting commands that
  reference foreign addresses, guessing buffer handles, dma-buf imports it
  wasn't given); all must fail. Canary test: one process fills VRAM and GTT
  buffers with a canary and frees them, including through a context kill
  and an adapter reset; another allocates until it has reused that memory
  and reads it through the GPU and through CPU mappings; no canary byte is
  found.
- **Hang recovery:** a hung engine is reset within 2 seconds without losing
  the desktop session; only the guilty context is killed. When engine reset
  fails, the whole adapter is reset: the session must survive (the
  compositor rebuilds its GPU state, other apps get a device-lost error),
  and adapter reset time is measured and published separately.
- **Clean-room process.** Public documentation for AMD and Intel GPUs leaves
  out some initialisation sequences that only exist in the GPL Linux
  drivers. We never read those drivers. Missing information comes from the
  public register documentation, from observing the hardware (traces of the
  device's behaviour under other OSes, captured at the bus or MMIO level by
  a tracing tool, never from source code), or from a written specification
  produced by a separate person who studied the behaviour, so the
  implementer never sees GPL code. The process is written down and
  followed for every GPU driver.
- **Done-when (Phase 8)** includes milestone 11's suite in
  [compat.md](compat.md), not just a game benchmark: Mesa's tests, piglit,
  the pinned Vulkan Conformance Test Suite subset and the IGT subset, each
  at a 90% pass rate and 100% of its security-class tests, every rate
  published on the scorecard.
