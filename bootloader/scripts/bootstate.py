#!/usr/bin/env python3
"""Reads and writes Optimal Boot's loader state in an OVMF variable store.

An independent encoder of the record in core/src/bootstate.rs, so the boot
tests check the loader against a second implementation of the layout.

  bootstate.py get <vars.fd>
      prints each variable as `<name> <version> <active> <triesA> <triesB>
      <flagsA> <flagsB>` (then `commit <n>` and `resume <slot>` if set) or
      `<name> invalid` / `<name> missing`
  bootstate.py get-floor <vars.fd>
      prints the floor variable: its value, `missing`, `invalid` or
      `attributes <hex>`
  bootstate.py set <vars.fd> <out.fd> <var 1|2> <version> <active A|B>
                   <triesA> <triesB> <flagsA> <flagsB> [<n> [<A|B>]]
      flags: g (good), b (bad), gb, or -; n: a pending "commit SVN n"
      request; the last: the slot a hibernation image was made by
  bootstate.py raw <vars.fd> <out.fd> <var 1|2> <hex bytes>
      stores arbitrary bytes (a torn or forged record)
  bootstate.py srk <vars.fd> <out.fd> <hex SRK name>
      stores a fresh state (version 1, slot A, 3 tries each) in variable 1
      that records this SRK name, as a system with a set-up TPM has
  bootstate.py floor <vars.fd> <out.fd> <floor> [<attrs hex> [damaged]]
      stores the B2 floor variable OptimalBootFloor (core/src/floorvar.rs):
      "OPTFLR01", the floor as a little-endian u64, CRC-32C of those 16
      bytes. Attributes default to 0x3 (non-volatile, boot services only);
      "damaged" flips a bit of the CRC
  bootstate.py loaders <vars.fd> <out.fd> <order, e.g. A or AB> <next: A|B|->
      a boot entry for each loader copy (Boot0A0A and Boot0A0B, on the
      partition build-images.sh makes), BootOrder and, unless -, BootNext
  bootstate.py boot-vars <vars.fd>
      prints which copies BootOrder starts with, and BootNext
"""
import struct
import sys

from virt.firmware.efi import devpath, efivar, guids, ucs16
from virt.firmware.varstore import autodetect

GUID = "3cca6d73-d5eb-4d0b-bcf8-d3a3ab403d90"
NAMES = {"1": "OptimalBootState1", "2": "OptimalBootState2"}
ATTRS = 0x7  # non-volatile, boot services, runtime
LEN = 256
LOADERS = {"A": 0x0A0A, "B": 0x0A0B}


def crc32c(data):
    crc = 0xFFFFFFFF
    for b in data:
        crc ^= b
        for _ in range(8):
            crc = (crc >> 1) ^ (0x82F63B78 if crc & 1 else 0)
    return crc ^ 0xFFFFFFFF


assert crc32c(b"123456789") == 0xE3069283


def flags(s):
    return (1 if "g" in s else 0) | (2 if "b" in s else 0)


def encode(version, active, ta, tb, fa, fb, srk=b"", commit=0, resume=None):
    b = bytearray(LEN)
    b[0:8] = b"OPTBST01"
    b[8:16] = struct.pack("<Q", version)
    b[16] = {"A": 0, "B": 1}[active]
    b[17], b[18], b[19], b[20] = ta, tb, flags(fa), flags(fb)
    b[21] = 3  # loader tries
    assert len(srk) <= 66
    b[22] = {None: 0, "A": 1, "B": 2}[resume]
    b[23] = len(srk)
    b[24:32] = struct.pack("<Q", commit)
    b[40:40 + len(srk)] = srk
    b[252:256] = struct.pack("<I", crc32c(bytes(b[:252])))
    return bytes(b)


def decode(b):
    if len(b) != LEN or b[:8] != b"OPTBST01":
        return None
    if struct.unpack("<I", b[252:256])[0] != crc32c(b[:252]):
        return None
    f = lambda x: ("g" if x & 1 else "") + ("b" if x & 2 else "") or "-"
    commit = struct.unpack("<Q", b[24:32])[0]
    return "%d %s %d %d %s %s" % (
        struct.unpack("<Q", b[8:16])[0], "AB"[b[16]], b[17], b[18], f(b[19]), f(b[20])) + (
        " commit %d" % commit if commit else "") + (" resume " + " AB"[b[22]] if b[22] else "")


def store_var(src, dst, which, data, name=None, attr=ATTRS):
    store = autodetect.open_varstore(src)
    vl = store.get_varlist()
    name = name or NAMES[which]
    vl[name] = efivar.EfiVar(ucs16.from_string(name), guid=guids.parse_str(GUID), attr=attr, data=data)
    store.write_varstore(dst, vl)


def encode_floor(floor):
    b = b"OPTFLR01" + struct.pack("<Q", floor)
    return b + struct.pack("<I", crc32c(b))


def main():
    cmd = sys.argv[1]
    if cmd == "get":
        vl = autodetect.open_varstore(sys.argv[2]).get_varlist()
        for which in ("1", "2"):
            name = NAMES[which]
            var = vl.get(name)
            if var is None or str(var.guid) != GUID:
                print(name, "missing")
            elif var.attr != ATTRS:
                print(name, "attributes %#x" % var.attr)
            else:
                print(name, decode(bytes(var.data)) or "invalid")
    elif cmd == "set":
        src, dst, which, version, active, ta, tb, fa, fb = sys.argv[2:11]
        commit = int(sys.argv[11]) if len(sys.argv) > 11 else 0
        resume = sys.argv[12] if len(sys.argv) > 12 else None
        store_var(src, dst, which,
                  encode(int(version), active, int(ta), int(tb), fa, fb, commit=commit, resume=resume))
    elif cmd == "raw":
        src, dst, which, hexdata = sys.argv[2:]
        store_var(src, dst, which, bytes.fromhex(hexdata))
    elif cmd == "srk":
        src, dst, name = sys.argv[2:]
        store_var(src, dst, "1", encode(1, "A", 3, 3, "-", "-", bytes.fromhex(name)))
    elif cmd == "floor":
        src, dst, floor = sys.argv[2:5]
        attr = int(sys.argv[5], 16) if len(sys.argv) > 5 else 0x3
        data = bytearray(encode_floor(int(floor)))
        if len(sys.argv) > 6 and sys.argv[6] == "damaged":
            data[19] ^= 1
        store_var(src, dst, None, bytes(data), name="OptimalBootFloor", attr=attr)
    elif cmd == "get-floor":
        var = autodetect.open_varstore(sys.argv[2]).get_varlist().get("OptimalBootFloor")
        if var is None or str(var.guid) != GUID:
            print("missing")
        elif var.attr != 0x3:
            print("attributes %#x" % var.attr)
        else:
            data = bytes(var.data)
            floor = struct.unpack("<Q", data[8:16])[0] if len(data) == 20 else 0
            print(floor if data == encode_floor(floor) else "invalid")
    elif cmd == "loaders":
        src, dst, order, nxt = sys.argv[2:]
        store = autodetect.open_varstore(src)
        vl = store.get_varlist()
        for c in "AB":
            hd = devpath.DevicePathElem()
            # build-images.sh: partition 1, from sector 2048. Firmware finds
            # the partition by its GUID; the size is not compared.
            hd.set_gpt(1, 2048, 2048, "0b0071a1-0000-4000-8000-0000000aa27a")
            path = devpath.DevicePath.filepath("\\EFI\\optimal\\loader-%s\\optimal-boot.efi" % c.lower())
            path.insert(0, hd)
            vl.set_boot_entry(LOADERS[c], "Optimal loader " + c, path)
        for c in order:
            vl.append_boot_order(LOADERS[c])
        if nxt != "-":
            vl.set_boot_next(LOADERS[nxt])
        store.write_varstore(dst, vl)
    elif cmd == "boot-vars":
        vl = autodetect.open_varstore(sys.argv[2]).get_varlist()
        names = {v: k for k, v in LOADERS.items()}
        order = vl.get("BootOrder")
        ids = [n for (n,) in struct.iter_unpack("<H", bytes(order.data))] if order else []
        lead = ""
        for n in ids:
            if n not in names:
                break
            lead += names[n]
        nxt = vl.get("BootNext")
        print("order", lead or "-", "next",
              names.get(struct.unpack("<H", bytes(nxt.data))[0], "?") if nxt else "-")
    else:
        sys.exit(__doc__)


main()
