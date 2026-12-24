# CPU microcode in the image

Vendor binaries, used as data and not kept in this repository.
`scripts/fetch-microcode.sh` fetches them, checks every file against a
pinned SHA-256 sum and joins them, whole and unmodified, into the one module
the kernel reads (`design/boot.md`, "Microcode").

| Vendor | Release | Source | Pinned commit | Licence |
|---|---|---|---|---|
| Intel | microcode-20261110 | github.com/intel/Intel-Linux-Processor-Microcode-Data-Files, `intel-ucode/` | `d71fe4e2f0f70a49ebbac7f2c7e915f181361974` | [LICENSE.intel](LICENSE.intel) |
| AMD | 2026-12-10 | gitlab.com/kernel-firmware/linux-firmware, `amd-ucode/` | `d418cdea2c593f58f08dc0bde55bd87a9418fab6` | [LICENSE.amd](LICENSE.amd) |

Both licences allow redistribution in binary form if the licence goes with
the files, so this folder is copied to `/licenses/microcode` on every image
that carries them. Intel's requires the files to be unmodified. Both forbid
reverse engineering them and using the vendor's name to promote a product.

Left out:

- Intel's files for CPUs without a 64-bit mode (06-00 to 06-0e), which can't
  run Optimal.
- Intel's files for the Xeons from Ice Lake on: 06-6a, 06-6c, 06-8f, 06-cf,
  06-ad, 06-ae, 06-af and 06-dd (Xeon Scalable from the 3rd generation's Ice
  Lake parts, Xeon 6, Xeon D-1700 and D-2700, and the workstation Xeons on
  the same chips). They are 12 MB of Intel's 19, and Limine on UEFI runs out
  of memory loading them on a PC with 128 MiB. These CPUs keep the microcode
  their firmware loaded.
- Intel's `intel-ucode-with-caveats/` folder (one file, Broadwell-EP
  06-4f-01), which Intel keeps apart because loading it needs special
  handling.

A file that is byte for byte the same as an earlier one goes in once.

To update: change the commits and sums in the script and the table here. The
script refuses a release whose licence differs from the copy in this folder.
