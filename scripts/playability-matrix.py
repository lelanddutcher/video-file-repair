#!/usr/bin/env python3
"""Writes this system's section of docs/testing/playability-matrix.md from a test run.

Why: the rule table (docs/design/playability.md) comes from documentation. This page shows what
the player checks measured on a real computer, on the synthetic fixtures the tests make with
ffmpeg. It replaces guesses with measurements where they disagree.

Usage, from the repository root, after `cargo test -p footagefix-core` made the fixtures:

    python3 -I scripts/playability-matrix.py [footagefix-binary]

The binary defaults to target/release/footagefix. The script diagnoses every file in the
newest target/fixtures/<hash>/ folder and rewrites the section of this system (macOS or
Windows) between its markers; other sections stay. Media never enters git: only the
fixtures' recipe names and the results are written.
"""
import datetime
import json
import os
import platform
import subprocess
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
DOC = os.path.join(ROOT, "docs", "testing", "playability-matrix.md")
FAMILIES = [("apple", "QuickTime Player"), ("apple_pro", "Final Cut Pro"),
            ("windows_media", "Windows Media Player"), ("vlc_class", "VLC")]


def fixtures():
    base = os.path.join(ROOT, "target", "fixtures")
    dirs = [os.path.join(base, d) for d in os.listdir(base)]
    newest = max(dirs, key=os.path.getmtime)
    return sorted(os.path.join(newest, f) for f in os.listdir(newest)
                  if not f.startswith(".") and os.path.getsize(os.path.join(newest, f)) > 0)


def cell(r):
    if r is None:
        return "–"
    p = r["plays"]
    k = p["kind"]
    if k == "yes":
        text = "yes"
    elif k == "with_issues":
        text = "yes, " + ", ".join(i["kind"].replace("_", " ") for i in p["issues"])
    elif k == "no":
        text = "no: " + p["reason"]["kind"].replace("_", " ")
    else:
        text = "unknown"
    if r["source"]["kind"] == "rule":
        text = f"_expected {text}_"
    return text


def row(cli, path):
    out = subprocess.run([cli, "--json", "diagnose", path], capture_output=True, text=True,
                         timeout=300).stdout
    for line in out.splitlines():
        try:
            d = json.loads(line).get("diagnosis")
        except ValueError:
            continue
        if d:
            res = {r["family"]: r for r in d["playability"]["results"]}
            dec = (d["playability"].get("decision") or {}).get("kind", "–").replace("_", " ")
            return [os.path.basename(path)] + [cell(res.get(f)) for f, _ in FAMILIES] + [dec]
    return [os.path.basename(path)] + ["error"] * (len(FAMILIES) + 1)


def main():
    cli = sys.argv[1] if len(sys.argv) > 1 else os.path.join(ROOT, "target", "release", "footagefix")
    system = {"Darwin": "macOS", "Windows": "Windows"}.get(platform.system(), platform.system())
    head = ["File"] + [n for _, n in FAMILIES] + ["Decision"]
    lines = [f"<!-- {system} start -->", f"## {system} {platform.release()}", "",
             f"Measured {datetime.date.today().isoformat()} on {platform.machine()}. "
             "Italic cells come from the rule table, not from a measurement.", "",
             "| " + " | ".join(head) + " |", "|" + "---|" * len(head)]
    lines += ["| " + " | ".join(row(cli, p)) + " |" for p in fixtures()]
    lines += [f"<!-- {system} end -->"]
    text = open(DOC).read() if os.path.exists(DOC) else ""
    start, end = f"<!-- {system} start -->", f"<!-- {system} end -->"
    if start in text:
        a, b = text.index(start), text.index(end) + len(end)
        text = text[:a] + "\n".join(lines) + text[b:]
    else:
        text = text.rstrip("\n") + "\n\n" + "\n".join(lines) + "\n"
    open(DOC, "w").write(text)
    print(f"wrote the {system} section of {os.path.relpath(DOC, ROOT)}")


if __name__ == "__main__":
    main()
