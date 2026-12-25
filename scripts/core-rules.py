#!/usr/bin/env python3
"""Checks the rules of design/core.md that a compiler doesn't:

- every toolchain file in the repository names one exact version, the same,
- every GitHub Action is pinned by commit,
- every crate of the kernel and the loader outside tier 0 forbids unsafe code,
- design/unsafe.toml lists every module with `unsafe` in it, with the hash of
  the whole module, so that a change to one shows up in review,
- the kernel's binary has no code in it from outside this repository,
- no more modules of the kernel are excused from the panic lints than were
  when the rule came in,
- tier 0 and its shims stay under their caps.

    core-rules.py             check, and print the sizes
    core-rules.py --update    write the hashes and counts of design/unsafe.toml
                              (a module that changed loses its review)

Lines are counted without blank lines and comments. Modules that are only in
test builds (`cfg(feature = "ktest")`, `cfg(test)`) are inventoried too, but
they don't ship and don't count towards the caps.
"""
import hashlib
import json
import re
import subprocess
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
INVENTORY = ROOT / "design" / "unsafe.toml"

# Tier 0: the only crates allowed `unsafe`. Until the kernel's and the loader's
# are split up as design/core.md lays out, the line runs between modules: one
# with `unsafe` in it is tier 0, whatever else it holds, and is inventoried;
# one without is not.
KERNEL_TIER0 = ["kernel", "crates/sync"]
LOADER_TIER0 = ["bootloader/handoff", "bootloader/loader", "bootloader/bios"]
# Tools and test images: never part of an installed system.
NOT_SHIPPED = ["bootloader/conformance", "bootloader/quirk", "bootloader/install", "bootloader/sign"]

CAPS = {"kernel": (15000, 3000), "loader": (3000, 1500)}
# The loader is over its caps (ROADMAP.md, "What Phase 1 still lacks"): these
# are its sizes today, which may only shrink.
OVER = {"loader": (36922, 2818)}

# Modules older than the panic lints that still allow one for the whole file.
# This number may only shrink.
EXEMPT = 24

# What makes a tier-0 module a shim (design/verification.md): assembly,
# target-specific code, or its own access to hardware or physical memory.
SHIM = re.compile(r"asm!|\btarget_arch\b|core::arch::|\b(read|write)_volatile\b")

errors = []


def fail(message):
    errors.append(message)


def strip(source):
    """The source without comments, and with the contents of strings gone."""
    out, i, n = [], 0, len(source)
    while i < n:
        c = source[i]
        if source.startswith("//", i):
            i = source.find("\n", i)
            i = n if i < 0 else i
        elif source.startswith("/*", i):
            depth, i = 1, i + 2
            while depth and i < n:
                if source.startswith("/*", i):
                    depth, i = depth + 1, i + 2
                elif source.startswith("*/", i):
                    depth, i = depth - 1, i + 2
                else:
                    if source[i] == "\n":
                        out.append("\n")
                    i += 1
        elif m := re.compile(r'(?<![A-Za-z0-9_])b?r(#*)"').match(source, i):
            end = source.find('"' + m[1], m.end())
            out.append('"s' + "\ns" * source.count("\n", i, end) + '"')
            i = end + 1 + len(m[1])
        elif c == '"':
            j = i + 1
            while source[j] != '"':
                j += 2 if source[j] == "\\" else 1
            out.append('"s' + "\ns" * source.count("\n", i, j) + '"')
            i = j + 1
        elif m := re.compile(r"'(\\[^\n]{1,10}?|[^\\'\n])'").match(source, i):
            out.append("' '")
            i = m.end()
        else:
            out.append(c)
            i += 1
    return "".join(out)


def lines(code):
    return sum(1 for line in code.splitlines() if line.strip())


def without_test_items(code):
    """The code without inline `#[cfg(test)] mod x { ... }` blocks."""
    while m := re.search(r"#\[cfg\((?:test|kani|all\(test[^\]]*|feature = \"s\")\)\]\s*(?:pub(?:\([a-z]+\))? )?mod \w+ \{", code):
        depth, i = 1, m.end()
        while depth:
            depth += {"{": 1, "}": -1}.get(code[i], 0)
            i += 1
        code = code[: m.start()] + code[i:]
    return code


def has_unsafe(code):
    return re.search(r"\bunsafe\b", re.sub(r"\bunsafe_\w+", "", code))


def modules(crate):
    """(path, stripped code, whether it ships) of every module of a crate."""
    base = ROOT / crate / "src"
    test = set()
    found = {}
    for path in sorted(base.rglob("*.rs")):
        source = path.read_text()
        found[path] = strip(source)
        here = path.parent if path.name in ("main.rs", "lib.rs", "mod.rs") else path.with_suffix("")
        gate = r"#\[cfg\((?:test|kani|loom|feature = \"ktest\")\)\]\s*(?:pub(?:\([a-z]+\))? )?mod (\w+);"
        for name in re.findall(gate, source):
            test |= {here / f"{name}.rs", here / name}
    for path, code in found.items():
        yield path, code, not any(p in test for p in [path, *path.parents])


def check_pins():
    channels = {}
    for path in ROOT.glob("*/rust-toolchain.toml"):
        channels[path] = tomllib.loads(path.read_text())["toolchain"]["channel"]
    for path, channel in channels.items():
        if not re.fullmatch(r"\d+\.\d+\.\d+", channel):
            fail(f"{path.relative_to(ROOT)}: `{channel}` is not an exact version")
    if len(set(channels.values())) != 1:
        fail(f"the toolchain files differ: {sorted(set(channels.values()))}")
    for path in ROOT.glob(".github/workflows/*.yml"):
        for used in re.findall(r"uses:\s*(\S+)", path.read_text()):
            if not used.startswith("./") and not re.search(r"@[0-9a-f]{40}$", used):
                fail(f"{path.relative_to(ROOT)}: {used} is not pinned by commit")


def check_forbid():
    crates = [p.parent for p in ROOT.glob("crates/*/Cargo.toml")]
    crates += [p.parent for p in ROOT.glob("bootloader/*/Cargo.toml")]
    for crate in crates:
        name = str(crate.relative_to(ROOT))
        if name in KERNEL_TIER0 + LOADER_TIER0 + NOT_SHIPPED:
            continue
        for root in ("lib.rs", "main.rs"):
            path = crate / "src" / root
            if path.exists() and not re.search(r"^#!\[forbid\(unsafe_code\)\]", strip(path.read_text()), re.M):
                fail(f"{name}/src/{root}: not tier 0, so it has to say #![forbid(unsafe_code)]")


def check_exempt():
    exempt = [
        path.relative_to(ROOT)
        for crate in KERNEL_TIER0
        for path in sorted((ROOT / crate / "src").rglob("*.rs"))
        if re.search(r"^#!\[allow\([^\]]*older than the rule", path.read_text(), re.M)
    ]
    if len(exempt) != EXEMPT:
        fail(f"{len(exempt)} kernel modules are excused from the panic lints, not {EXEMPT}"
             + (": lower EXEMPT" if len(exempt) < EXEMPT else ": handle the error, or allow the one line"))


def dependencies(manifest, target, package):
    """The outside crates that end up in the binary of `package`."""
    meta = json.loads(subprocess.run(
        ["cargo", "metadata", "--locked", "--format-version", "1", "--filter-platform", target],
        cwd=ROOT / manifest, check=True, stdout=subprocess.PIPE).stdout)
    packages = {p["id"]: p for p in meta["packages"]}
    nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
    todo = [i for i, p in packages.items() if p["name"] in package]
    seen = set()
    while todo:
        node = todo.pop()
        if node in seen:
            continue
        seen.add(node)
        for dep in nodes[node]["deps"]:
            if any(kind["kind"] is None for kind in dep["dep_kinds"]):
                todo.append(dep["pkg"])
    return [packages[i] for i in seen if packages[i]["source"]]


def inventory(update):
    old = {}
    if INVENTORY.exists():
        old = {m["path"]: m for m in tomllib.loads(INVENTORY.read_text()).get("module", [])}
    new = []
    for crate in KERNEL_TIER0 + LOADER_TIER0 + NOT_SHIPPED:
        for path, code, _ in modules(crate):
            if not has_unsafe(code):
                continue
            name = str(path.relative_to(ROOT))
            digest = hashlib.sha256(path.read_bytes()).hexdigest()
            entry = {
                "path": name,
                "sha256": digest,
                "blocks": len(re.findall(r"\bunsafe\s*\{", code)),
                "send_sync": re.findall(r"unsafe impl(?:<[^{]*?>)? (Send|Sync) for ([\w:]+)", code),
                "reviewed": old.get(name, {}).get("reviewed", "no"),
            }
            was = old.get(name, {}).get("sha256")
            if was != digest:
                entry["reviewed"] = "no"
                if not update:
                    fail(f"{name}: " + ("changed since" if was else "not in") + " design/unsafe.toml")
            new.append(entry)
    for gone in old.keys() - {e["path"] for e in new}:
        if not update:
            fail(f"{gone}: in design/unsafe.toml, but has no unsafe code now")
    if update:
        text = INVENTORY_HEAD
        for e in new:
            text += f'\n[[module]]\npath = "{e["path"]}"\nsha256 = "{e["sha256"]}"\nblocks = {e["blocks"]}\n'
            if e["send_sync"]:
                text += "send_sync = [" + ", ".join(f'"{t} for {n}"' for t, n in e["send_sync"]) + "]\n"
            text += f'reviewed = "{e["reviewed"]}"\n'
        INVENTORY.write_text(text)
    return new


INVENTORY_HEAD = """\
# Every module of the kernel and the loader that contains `unsafe`, with the
# SHA-256 of the whole module (design/core.md, "Unsafe inventory"). CI fails
# if one changes without this file: run `scripts/core-rules.py --update` and
# look at each module it touches as a whole, since the safe code next to an
# `unsafe` block often upholds what the block relies on.
#
# reviewed     who outside the change's author has read this exact version, or
#              "no". A change resets it. So far nobody has: the outside audit
#              of the Phase 1 core has not been held.
# send_sync    the module's `unsafe impl Send` and `Sync`; each one's reason is
#              the SAFETY comment above it, which clippy insists on.
"""


def sizes():
    for name, crates, manifest, target, package in (
        ("kernel", KERNEL_TIER0, "kernel", "x86_64-unknown-none", ["optimal-kernel"]),
        ("loader", LOADER_TIER0, "bootloader", "x86_64-unknown-uefi", LOADER_PACKAGES),
    ):
        total = shim = 0
        for crate in crates:
            here = shims = 0
            for _, code, ships in modules(crate):
                if ships and has_unsafe(code):
                    count = lines(without_test_items(code))
                    here += count
                    shims += count if SHIM.search(code) else 0
            print(f"{name}: {crate}: {here} lines, {shims} of them in shims")
            total, shim = total + here, shim + shims
        outside = dependencies(manifest, target, package)
        if name == "kernel" and outside:
            fail(f"kernel: it ships outside code: {[p['name'] for p in outside]}")
        for package in outside:
            base = Path(package["manifest_path"]).parent / "src"
            code = [strip(p.read_text()) for p in base.rglob("*.rs")]
            if any(re.search(r"\bunsafe\s*(\{|fn|impl)", c) for c in code):
                count = sum(lines(without_test_items(c)) for c in code)
                print(f"{name}: {package['name']} {package['version']} (dependency): {count} lines")
                total += count
        cap, shim_cap = CAPS[name]
        print(f"{name}: tier 0 is {total} lines, its cap {cap}; shims {shim}, their cap {shim_cap}")
        limit, shim_limit = OVER.get(name, CAPS[name])
        if total > limit:
            fail(f"{name}: tier 0 has {total} lines, more than {limit}")
        if shim > shim_limit:
            fail(f"{name}: shims have {shim} lines, more than {shim_limit}")
        if name in OVER:
            print(f"{name}: OVER ITS CAPS, held at {limit} and {shim_limit}")


LOADER_PACKAGES = []
for crate in LOADER_TIER0:
    LOADER_PACKAGES.append(tomllib.loads((ROOT / crate / "Cargo.toml").read_text())["package"]["name"])

if sys.argv[1:] not in ([], ["--update"]):
    sys.exit(__doc__)
check_pins()
check_forbid()
check_exempt()
inventory(sys.argv[1:] == ["--update"])
sizes()
for error in errors:
    print(f"ERROR: {error}")
sys.exit(1 if errors else 0)
