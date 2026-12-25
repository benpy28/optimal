#!/usr/bin/env python3
"""Limine's part of an image's chain of hashes.

    check-image.py --enroll <limine.conf> <file>...
        writes the BLAKE2B of limine.conf into every copy of Limine in the
        files, so that each refuses to go on with any other limine.conf
    check-image.py <image.iso>
        checks that chain in a finished image: every copy of Limine in it has
        the hash of the image's own limine.conf, and every file limine.conf
        loads has its hash there
    check-image.py --prove <image.iso>
        checks it, then damages it in memory in each way the check has to
        find, and fails if it finds any of them right

`limine enroll-config` writes only the first copy in a file, and
limine-uefi-cd.bin holds one for each architecture.

The chain only means something from a Limine that was itself checked: under
Secure Boot, once it is signed. A BIOS PC checks nothing before it.
"""
import hashlib
import re
import subprocess
import sys
import tempfile
from pathlib import Path

SIGNATURE = b"++CONFIG_B2SUM_SIGNATURE++"
# Where Limine is started from: BIOS, UEFI from the CD image, UEFI by file.
LOADERS = ["boot/limine/limine-bios.sys", "boot/limine/limine-uefi-cd.bin",
           "EFI/BOOT/BOOTX64.EFI", "EFI/BOOT/BOOTIA32.EFI"]


def b2(data):
    return hashlib.blake2b(data).hexdigest()


def enrolled(data):
    """The hash each copy of Limine in `data` holds."""
    return [data[m.end():m.end() + 128].decode("latin-1") for m in re.finditer(re.escape(SIGNATURE), data)]


def enroll(conf, files):
    digest = b2(Path(conf).read_bytes()).encode()
    for name in files:
        path = Path(name)
        data, copies = re.subn(re.escape(SIGNATURE) + rb"[0-9a-f]{128}", SIGNATURE + digest, path.read_bytes())
        if not copies:
            sys.exit(f"ERROR: no Limine in {name}")
        path.write_bytes(data)


def read(image):
    """Every file in the image, and the image itself as a file named ''."""
    with tempfile.TemporaryDirectory() as folder:
        subprocess.run(["xorriso", "-osirrox", "on", "-indev", image, "-extract", "/", folder],
                       check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        subprocess.run(["chmod", "-R", "u+rwX", folder], check=True)
        files = {str(p.relative_to(folder)): p.read_bytes() for p in Path(folder).rglob("*") if p.is_file()}
    files[""] = Path(image).read_bytes()
    return files


def problems(files):
    found = []
    configs = [name for name in files if name.lower().endswith("limine.conf")]
    if configs != ["boot/limine/limine.conf"]:
        return [f"the image has these for limine.conf: {configs}"]
    conf = files[configs[0]]
    for name in LOADERS + [""]:
        hashes = enrolled(files.get(name, b""))
        if not hashes:
            found.append(f"no Limine in {name or 'the image'}")
        elif any(h != b2(conf) for h in hashes):
            found.append(f"{name or 'the image'}: a Limine without this limine.conf's hash")
    paths = re.findall(r"^\s*(\w*path)\s*:\s*(\S+)\s*$", conf.decode(), re.M | re.I)
    if not any(key == "kernel_path" for key, _ in paths):
        found.append("limine.conf names no kernel")
    for key, path in paths:
        m = re.fullmatch(r"boot\(\):/([^#]+)#([0-9a-f]{128})", path)
        if not m:
            found.append(f"{key}: {path} has no hash")
        elif b2(files.get(m[1], b"")) != m[2]:
            found.append(f"{key}: {m[1]} is not the file limine.conf has the hash of")
    return found


def prove(files):
    conf = "boot/limine/limine.conf"
    text = files[conf]
    zeros = SIGNATURE + b"0" * 128
    whole = re.escape(SIGNATURE) + rb"[0-9a-f]{128}"

    def last_unenrolled(data):
        last = [m.start() for m in re.finditer(whole, data)][-1]
        return data[:last] + zeros + data[last + len(zeros):]

    damage = {
        "limine.conf with a line added": {conf: text + b"    cmdline: x\n"},
        "a second limine.conf": {"EFI/BOOT/limine.conf": text},
        "a path without its hash": {conf: re.sub(rb"#[0-9a-f]{128}", b"", text, count=1)},
    }
    for name in LOADERS + [""]:
        damage[f"one unenrolled Limine in {name or 'the image'}"] = {name: last_unenrolled(files[name])}
    for name in re.findall(r"boot\(\):/([^#\s]+)#", text.decode()):
        middle = len(files[name]) // 2
        flipped = files[name][:middle] + bytes([files[name][middle] ^ 1]) + files[name][middle + 1:]
        damage[f"one bit of {name}"] = {name: flipped}
    missed = [what for what, change in damage.items() if not problems(files | change)]
    for what in missed:
        print(f"ERROR: the check doesn't find {what}")
    print(f"{len(damage)} kinds of damage tried, {len(missed)} missed")
    return missed


def main():
    args = sys.argv[1:]
    if len(args) >= 3 and args[0] == "--enroll":
        return enroll(args[1], args[2:])
    if len(args) not in (1, 2) or len(args) == 2 and args[0] != "--prove":
        sys.exit(__doc__)
    files = read(args[-1])
    found = problems(files)
    for problem in found:
        print(f"ERROR: {args[-1]}: {problem}")
    if not found:
        print(f"{args[-1]}: {len(enrolled(files['']))} copies of Limine, all with limine.conf's hash; every file it loads has its own")
    if found or len(args) == 2 and prove(files):
        sys.exit(1)


if __name__ == "__main__":
    main()
