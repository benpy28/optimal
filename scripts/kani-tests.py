#!/usr/bin/env python3
"""Runs the Kani proofs that proofs.toml lists, and each again with each of
its seeded bugs in the code, where it has to fail. As many at once as there
are CPUs. With arguments, only the proofs whose names hold one of them."""
import os
import re
import shutil
import subprocess
import sys
import time
import tomllib
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CRATES = ROOT / "build" / "kani-crates"
KANI = "0.68.0"


def run(name, proof, bug, number):
    """What is wrong with this run, or None."""
    # Each in a copy of its own, so that they can't take each other's builds.
    crates = CRATES / str(number)
    skip = shutil.ignore_patterns("target", "mutants.out*")
    shutil.copytree(ROOT / "crates", crates, ignore=skip)
    if bug:
        file = crates / proof["crate"] / bug["file"]
        text = file.read_text()
        for old, new in bug["edits"]:
            if text.count(old) != 1:
                return f"{name}: {old!r} is in {bug['file']} {text.count(old)} times"
            text = text.replace(old, new)
        file.write_text(text)
    start = time.monotonic()
    ran = subprocess.run(
        ["cargo", "kani", "--exact", "--harness", f"proofs::{proof['proof']}"],
        cwd=crates / proof["crate"], text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
    )
    shutil.rmtree(crates)
    out = ran.stdout
    failed = sorted(set(re.findall(r"^Failed Checks: (.*)$", out, re.M)))
    covers = re.search(r"(\d+) of (\d+) cover properties satisfied", out)
    done = "1 successfully verified harnesses, 0 failures, 1 total" in out
    if bug:
        # For the reason given, and not because a loop ran past its limit.
        ok = not done and any(bug["fails"] in f for f in failed) and not any("unwinding" in f for f in failed)
    else:
        # A cover that can't be reached means the proof says less than it seems to.
        ok = ran.returncode == 0 and done and not (covers and covers[1] != covers[2])
    if not ok:
        return f"{name}: failed checks {failed}, exit code {ran.returncode}\n{out[-3000:]}"
    print(f"{'found' if bug else 'proved'}  {name} ({time.monotonic() - start:.0f} s)", flush=True)
    return None


def main():
    proofs = tomllib.loads((ROOT / "proofs.toml").read_text())["kani"]
    # From here, so that rustup installs the crates' toolchain now if it is
    # missing: the runs below would all try to at the same time.
    version = subprocess.run(
        ["cargo", "kani", "--version"], cwd=ROOT / "crates", text=True, stdout=subprocess.PIPE
    ).stdout
    if KANI not in version:
        sys.exit(f"needs Kani {KANI}, not {version!r}")
    wrong = []
    listed = sorted((p["crate"], p["proof"]) for p in proofs)
    there = []
    for file in sorted(ROOT.glob("crates/*/src/proofs.rs")):
        crate = file.parent.parent.name
        there += [(crate, n) for n in re.findall(r"#\[kani::proof\]\n(?:#.*\n)*fn (\w+)", file.read_text())]
    if listed != sorted(there):
        wrong.append(f"proofs.toml lists {listed}, the crates have {sorted(there)}")

    jobs = []
    for p in proofs:
        name = f"{p['crate']}: {p['proof']}"
        if not p.get("bug"):
            wrong.append(f"{name} has no seeded bug")
        if sys.argv[1:] and not any(a in p["proof"] for a in sys.argv[1:]):
            continue
        jobs.append((name, p, None))
        jobs += [(f"{name}, with this bug: {b['what']}", p, b) for b in p.get("bug", [])]
    shutil.rmtree(CRATES, ignore_errors=True)
    with ThreadPoolExecutor(os.cpu_count()) as pool:
        wrong += filter(None, pool.map(lambda j: run(*j[1], j[0]), enumerate(jobs)))
    if wrong:
        sys.exit("\n".join(wrong))
    print(f"{len(jobs)} runs, all as they should be")


if __name__ == "__main__":
    main()
