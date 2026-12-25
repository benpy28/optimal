#!/usr/bin/env python3
"""Checks that the roadmap's done-whens and the design's tables name the same
gates (design/verification.md, "Proof targets"; design/threat-model.md, "Every
attack path"): for every phase, the proof targets and the attack rows that gate
in it, in both directions; and that every level is written own/effective.

It compares which target or row gates in which phase. Whether the words around
it agree is for a reader."""
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PHASE = r"(?:1[a-d]|4[ab]|1[0-2]|[1-9])"
LEVEL = r"(?:P\+B|B\+M|[PBMT])/T"
errors = []


def read(name):
    return (ROOT / name).read_text().replace("\\|", "/")  # a bar inside a table cell


roadmap = read("ROADMAP.md")
done = {}  # phase -> its text
for m in re.finditer(r"^### Phase (\w+)[^\n]*\n(.*?)(?=^### |^## |\Z)", roadmap, re.M | re.S):
    done[m[1]] = m[2]
# The file system track's done-when is a table cell.
done["fs"] = re.search(r"^\| Filesystem \|.*$", roadmap, re.M)[0].rstrip(" |")

# Proof targets: (target, phase) in the roadmap.
in_roadmap = set()
for phase, text in done.items():
    for m in re.finditer(r"Proof gates?(?: at 1a)?: (.*?)(?= Attack rows:|\n|\Z)", text, re.S):
        gates = m[1]
        # Phase 1 gives its parts one after the other: "At 1b: ...".
        parts = re.split(r"\bAt (1[a-d]): ", gates)
        first = "1a" if phase == "1" else phase
        for part, words in zip([first, *parts[1::2]], parts[0::2]):
            for clause in words.split(";"):
                if t := re.match(r"\s*(?:and )?target (\d+[a-c]?s?)\b", clause):
                    in_roadmap.add((t[1], part))

verification = read("design/verification.md")
in_table = set()
for row in re.findall(r"^\| (\d+[a-cs]?) \| [^|]* \| ([^|]*) \|", verification, re.M):
    target, gate = row
    # What a phase covers is in brackets, and may name other numbers.
    gate = re.sub(r"\([^()]*\)", "", re.sub(r"\([^()]*\([^()]*\)[^()]*\)", "", gate))
    gate = re.sub(r"file system track's done-when", "at fs", gate)
    found = re.findall(rf"(?:\bat|\bfrom|\band|,|\bextended at) ({PHASE}|fs)\b", gate)
    in_table |= {(target, p) for p in found}

for target, phase in sorted(in_table - in_roadmap):
    errors.append(f"target {target} gates at {phase} in design/verification.md, not in ROADMAP.md")
for target, phase in sorted(in_roadmap - in_table):
    errors.append(f"target {target} gates at {phase} in ROADMAP.md, not in design/verification.md")

# Attack rows.
attacks = read("design/threat-model.md").split("## Every attack path", 1)[1]
rows = {}
for name, test in re.findall(r"^\| ((?:A\d|Promise \d) → [^|]*?) \| [^|]* \| ([^|]*) \|", attacks, re.M):
    phases = set()
    for group in re.findall(r"\(([^()]*(?:\([^()]*\)[^()]*)*)\)", test):
        if m := re.match(rf"({PHASE})\b(?=$|[,;:]| \w)", group):
            phases.add(m[1])
    rows[name] = {"1" if p[0] == "1" and p[1:] in tuple("abcd") else p for p in phases}
for phase, text in done.items():
    for m in re.finditer(r"Attack rows: (.*?)(?=\n|\Z)", text, re.S):
        listed = m[1]
        for name in rows:
            if name in listed:
                rows[name].discard(phase)
            elif phase in rows[name]:
                errors.append(f"{name}: gates at {phase} in design/threat-model.md, not in ROADMAP.md")
                rows[name].discard(phase)
        for name in re.findall(r"(?:^|; )((?:A\d|Promise \d) → [^;(]*)", re.sub(r"\([^()]*(?:\([^()]*\)[^()]*)*\)", "", listed)):
            name = name.strip().rstrip(".").strip()
            if not any(name in row or row in name for row in rows):
                errors.append(f"{name}: in ROADMAP.md at {phase}, no row in design/threat-model.md")

# Levels.
for path in [ROOT / "ROADMAP.md", *(ROOT / "design").glob("*.md")]:
    for n, line in enumerate(path.read_text().splitlines(), 1):
        for m in re.finditer(r"\btarget \d+[a-cs]?\b(?!, which)[^.;|]{0,40}? at (P\+B|B\+M|[PBMT])(?![/\w+])", line):
            errors.append(f"{path.relative_to(ROOT)}:{n}: a level without its effective one: {m[0]}")

print(f"{len(in_roadmap)} proof gates and {len(rows)} attack rows")
for error in errors:
    print(f"ERROR: {error}")
sys.exit(1 if errors else 0)
