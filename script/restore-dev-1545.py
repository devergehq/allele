#!/usr/bin/env python3
"""DEV-1545: restore Deverge and Trilogy Care workspace membership.

Keeps each workspace.toml's CURRENT entries for its real members (so today's
settings edits, e.g. tc-price-book's terminals, survive) and drops every other
[[project]] block. Text-based: every key in a kept block is preserved byte for
byte, in the members' original order.

  python3 -I script/restore-dev-1545.py                      # dry run: shows what it would keep/drop
  python3 -I script/restore-dev-1545.py --snapshot-dir DIR   # also cross-check against the Time Machine copies
                                                      # (DIR/deverge.toml, DIR/trilogy-care.toml)
  python3 -I script/restore-dev-1545.py --write              # apply; refuses while Allele is running

--write first copies each file to workspace.toml.polluted-20261216.
"""
import os
import re
import subprocess
import sys

HOME = os.path.expanduser("~")
ROOT = os.path.join(HOME, ".allele", "workspaces")

MEMBERS = {
    "deverge": [
        "Documents/Deverge/deverge-family-trust",
        "Sites/clients/deverge/allele",
        "Sites/clients/deverge/branding",
        "Sites/clients/deverge/budget-app",
        "Sites/clients/deverge/claude-tts",
        "Sites/clients/deverge/db-mcp",
        "Sites/clients/deverge/deverge-books",
        "Sites/clients/deverge/email-client",
        "Sites/clients/deverge/linear-mcp",
        "Sites/clients/deverge/locus",
        "Sites/clients/deverge/review-desk",
        "Sites/clients/deverge/runtime-debugger",
        "Sites/clients/deverge/timesheeting",
        "Sites/clients/deverge/timing-mcp",
        "Sites/clients/dark-circuit-studios/the-long-burn",
    ],
    "trilogy-care": [
        "Sites/clients/trilogy-care/tc-app-theme",
        "Sites/clients/trilogy-care/tc-docs",
        "Sites/clients/trilogy-care/tc-portal",
        "Sites/clients/trilogy-care/tc-price-book",
    ],
}


def split(text):
    """Header (before the first [[project]]) and one block per [[project]]."""
    parts = re.split(r"(?m)^(?=\[\[project\]\]\s*$)", text)
    return parts[0], parts[1:]


def field(block, key):
    m = re.search(rf'(?m)^{key} = "([^"]*)"', block)
    return m.group(1) if m else None


def rel(path):
    return path[len(HOME) + 1 :] if path and path.startswith(HOME + "/") else path


def plan(ws, snapshot_dir):
    file = os.path.join(ROOT, ws, "workspace.toml")
    text = open(file, encoding="utf-8").read()
    header, blocks = split(text)
    want = MEMBERS[ws]
    keep = [b for b in blocks if rel(field(b, "path")) in want]
    drop = [b for b in blocks if rel(field(b, "path")) not in want]
    order = {p: i for i, p in enumerate(want)}
    keep.sort(key=lambda b: order[rel(field(b, "path"))])
    found = [rel(field(b, "path")) for b in keep]
    problems = []
    missing = [p for p in want if p not in found]
    if missing:
        problems.append(f"members not in the current file: {missing}")
    if len(found) != len(set(found)):
        problems.append("a member is listed twice")
    if snapshot_dir:
        snap = open(os.path.join(snapshot_dir, f"{ws}.toml"), encoding="utf-8").read()
        _, sblocks = split(snap)
        sids = {field(b, "id") for b in sblocks}
        kids = {field(b, "id") for b in keep}
        if sids != kids:
            problems.append(
                f"snapshot ids differ: only in snapshot {sorted(sids - kids)}, "
                f"only in restore {sorted(kids - sids)}"
            )
        else:
            print(f"  snapshot cross-check: the {len(sids)} ids match")
    return file, header + "".join(keep), found, drop, problems


def allele_running():
    """The Allele app itself, from /Applications or a dev build. Not the
    `Allele --mcp-serve` bridges sessions start: those hold no workspace."""
    out = subprocess.run(["ps", "-axo", "args="], capture_output=True, text=True).stdout
    for line in out.splitlines():
        args = line.split()
        if args and os.path.basename(args[0]) == "Allele" and "--mcp-serve" not in args:
            return True
    return False


def main():
    write = "--write" in sys.argv
    snapshot_dir = None
    if "--snapshot-dir" in sys.argv:
        snapshot_dir = sys.argv[sys.argv.index("--snapshot-dir") + 1]
    if write and allele_running():
        sys.exit("Allele is running. Quit it (⌘Q) first: an open window rewrites these files.")
    results = []
    for ws in MEMBERS:
        print(f"== {ws}")
        file, new_text, found, drop, problems = plan(ws, snapshot_dir)
        print(f"  keep {len(found)}: " + ", ".join(p.rsplit('/', 1)[-1] for p in found))
        print(f"  drop {len(drop)}: " + ", ".join(rel(field(b, 'path')).rsplit('/', 1)[-1] for b in drop))
        for p in problems:
            print(f"  PROBLEM: {p}")
        results.append((file, new_text, problems))
    if any(p for _, _, p in results):
        sys.exit("Not writing: fix the problems above first.")
    if not write:
        print("\nDry run. Nothing written. Re-run with --write (Allele quit) to apply.")
        return
    for file, new_text, _ in results:
        backup = file + ".polluted-20261216"
        if not os.path.exists(backup):
            with open(file, "rb") as src, open(backup, "wb") as dst:
                dst.write(src.read())
        tmp = file + ".restore-tmp"
        with open(tmp, "w", encoding="utf-8") as f:
            f.write(new_text)
        os.replace(tmp, file)
        print(f"wrote {file} (backup {backup})")


if __name__ == "__main__":
    main()
