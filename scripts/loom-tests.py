#!/usr/bin/env python3
"""Runs the loom models that proofs.toml lists, then runs each again with
each of its seeded bugs in the code, where it has to fail."""
import os
import re
import shutil
import subprocess
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def cargo(crates, crate, preemptions, *test_args):
    env = os.environ | {
        "RUSTFLAGS": "--cfg loom",
        # Of its own for the copy with the bugs in it: cargo can take a build
        # of the same crate from elsewhere for this one's.
        "CARGO_TARGET_DIR": str(crates.parent / "build" / "loom"),
    }
    env.pop("LOOM_MAX_PREEMPTIONS", None)
    if preemptions != "unlimited":
        env["LOOM_MAX_PREEMPTIONS"] = str(preemptions)
    command = ["cargo", "test", "--locked", "--release", "--test", "loom", "--", *test_args]
    ran = subprocess.run(
        command, cwd=crates / crate, env=env, text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT
    )
    return ran.returncode, ran.stdout


def run(crates, model):
    return cargo(crates, model["crate"], model["preemptions"], "--exact", model["test"], "--nocapture")


def main():
    models = tomllib.loads((ROOT / "proofs.toml").read_text())["loom"]
    wrong = []

    listed = sorted((m["crate"], m["test"]) for m in models)
    there = []
    for file in sorted(ROOT.glob("crates/*/tests/loom.rs")):
        crate = file.parent.parent.name
        code, out = cargo(ROOT / "crates", crate, "unlimited", "--list")
        if code:
            sys.exit(out)
        there += [(crate, t) for t in re.findall(r"^(\w+): test$", out, re.M)]
    if listed != sorted(there):
        wrong.append(f"proofs.toml lists {listed}, the crates have {sorted(there)}")

    for m in models:
        name = f"{m['crate']}: {m['test']}"
        code, out = run(ROOT / "crates", m)
        states = re.findall(r"reached: (.*)$", out, re.M)
        if code or "1 passed" not in out:
            wrong.append(f"{name} fails\n{out}")
        elif states != m["states"]:
            wrong.append(f"{name} reached {states}, not {m['states']}")
        else:
            print(f"pass  {name}; preemptions: {m['preemptions']}; reached: {', '.join(states)}", flush=True)
        if not m.get("bug"):
            wrong.append(f"{name} has no seeded bug")

    # New modification times, or cargo would take what the last bug left built.
    crates = ROOT / "build" / "loom-bugs" / "crates"
    shutil.rmtree(crates, ignore_errors=True)
    skip = shutil.ignore_patterns("target", "mutants.out*")
    shutil.copytree(ROOT / "crates", crates, ignore=skip, copy_function=shutil.copyfile)
    for m in models:
        for bug in m.get("bug", []):
            name = f"{m['crate']}: {m['test']}, with this bug: {bug['what']}"
            file = crates / m["crate"] / bug["file"]
            right = text = file.read_text()
            for old, new in bug["edits"]:
                if text.count(old) != 1:
                    sys.exit(f"{name}: {old!r} is in {bug['file']} {text.count(old)} times")
                text = text.replace(old, new)
            file.write_text(text)
            _, out = run(crates, m)
            file.write_text(right)
            # A second panic while loom cleans up after the first aborts
            # the test, so there may be no "test result".
            if "running 1 test" not in out or "error: test failed" not in out:
                wrong.append(f"{name}: did not run and fail\n{out}")
            elif bug["fails"] not in out:
                wrong.append(f"{name}: failed another way\n{out}")
            else:
                print(f"found {name}", flush=True)

    for w in wrong:
        print(f"WRONG {w}")
    sys.exit(bool(wrong))


if __name__ == "__main__":
    main()
