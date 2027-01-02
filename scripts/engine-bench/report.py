#!/usr/bin/env python3
"""Summarize `run.sh compare` output: median, sample variance, std dev."""
import re
import statistics
import sys
from collections import OrderedDict

rows = OrderedDict()
for line in open(sys.argv[1]):
    side, name, _, secs, status, reqs, note = (line.rstrip("\n").split("\t") + [""])[:7]
    rows.setdefault(name, {}).setdefault(side, []).append((float(secs), status == "ok", note))


def cell(runs):
    good = [s for s, ok, _ in runs if ok]
    if len(good) < len(runs):
        note = next(n for _, ok, n in runs if not ok)
        return None, f"{len(good)}/{len(runs)} ok ({note.replace('|', '/')})"
    med = statistics.median(good)
    var = statistics.variance(good) if len(good) > 1 else 0.0
    return med, f"{med:.3f} s (var {var:.2g}, sd {var ** 0.5:.3f}, n={len(good)})"


print("| Scenario | Before median (var in s², sd in s) | After median (var in s², sd in s) | Speedup |")
print("| --- | --- | --- | ---: |")
for name, sides in rows.items():
    b, bc = cell(sides["before"])
    a, ac = cell(sides["after"])
    if a and b:
        gain = f"{b / a:.2f}x"
    elif a and (timeout := re.search(r"timeout>(\d+)s", bc)):
        gain = f">{int(timeout.group(1)) / a:.1f}x"
    else:
        gain = "now succeeds" if a else "-"
    print(f"| {name} | {bc} | {ac} | {gain} |")
