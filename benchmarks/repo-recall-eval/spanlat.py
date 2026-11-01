#!/usr/bin/env python3
"""One-shot recall wall time for a few span queries, the builds interleaved,
each build on its own copy of the store; then how many joined records each
build's top 80 holds.

Usage: spanlat.py REPS NAME=AXIL_BIN:DB [NAME=AXIL_BIN:DB ...]"""
import json
import statistics
import subprocess
import sys
import time

reps = int(sys.argv[1])
builds = {}
for arg in sys.argv[2:]:
    name, rest = arg.split("=", 1)
    exe, db = rest.rsplit(":", 1)
    builds[name] = (exe, db)
queries = [
    "everything we did in 2026",
    "boot budget changes since 2026-09-29",
    "what changed in the daemon in October",
]
hook = ["--recall-format", "context-block", "--budget", "2000", "--timeout-ms", "1800", "--top-k", "5"]
times = {(q, b): [] for q in queries for b in builds}
for r in range(reps):
    for q in queries:
        order = list(builds.items()) if r % 2 == 0 else list(reversed(builds.items()))
        for name, (exe, db) in order:
            t0 = time.perf_counter()
            subprocess.run([exe, "--db", db, "recall", q] + hook, capture_output=True)
            times[(q, name)].append((time.perf_counter() - t0) * 1000)
for q in queries:
    print(q)
    for name in builds:
        ts = times[(q, name)]
        print(f"  {name:8} median {statistics.median(ts):6.0f} ms  min {min(ts):6.0f}  max {max(ts):6.0f}")
for q in queries:
    for name, (exe, db) in builds.items():
        out = subprocess.run(
            [exe, "--db", db, "recall", q, "--top-k", "80", "--explain", "--recall-format", "full", "--no-widen"],
            capture_output=True, text=True,
        ).stdout
        try:
            hits = json.loads(out)
        except ValueError:
            print(q, name, "unparsable")
            continue
        joined = {}
        for h in hits:
            j = (h.get("explanation") or {}).get("joined_via")
            if j:
                joined[j] = joined.get(j, 0) + 1
        top5 = sum(1 for h in hits[:5] if (h.get("explanation") or {}).get("joined_via"))
        print(f"{q} | {name}: {len(hits)} results, joined {joined}, joined in top 5: {top5}")
