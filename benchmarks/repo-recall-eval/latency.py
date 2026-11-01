#!/usr/bin/env python3
"""One-shot hook-style recall latency, base vs head interleaved.
Usage: latency.py BASE_BIN BASE_DB HEAD_BIN HEAD_DB REPS"""
import json, statistics, subprocess, sys, time
bb, bdb, hb, hdb, reps = sys.argv[1:6]
reps = int(reps)
queries = [
    "how does the warm daemon lease the database to commands it does not run",
    "split long records into recall units per turn or fact",
    "what changed in the daemon in October",
    "boot budget changes since 2026-09-29",
    "entity extraction changes in the past month",
    "everything we did in 2026",
    "what did we change in recall last month",
]
def once(b, db, q):
    cmd = [b, "--db", db, "recall", q, "--recall-format", "context-block", "--budget", "2000", "--timeout-ms", "1800", "--top-k", "5"]
    t0 = time.perf_counter(); p = subprocess.run(cmd, capture_output=True, text=True); dt = time.perf_counter() - t0
    return dt, p.stdout, p.stderr
res = {q: {"base": [], "head": []} for q in queries}
outs = {}
timeouts = {"base": 0, "head": 0}
for r in range(reps):
    for q in queries:
        order = (("base", bb, bdb), ("head", hb, hdb)) if r % 2 == 0 else (("head", hb, hdb), ("base", bb, bdb))
        for tag, b, db in order:
            dt, out, err = once(b, db, q)
            res[q][tag].append(dt)
            if "exceeded" in err:
                timeouts[tag] += 1
            outs.setdefault(q, {})[tag] = out
for q in queries:
    mb, mh = statistics.median(res[q]["base"]), statistics.median(res[q]["head"])
    same = outs[q]["base"] == outs[q]["head"]
    print(f"{mb*1000:7.0f} ms -> {mh*1000:7.0f} ms ({(mh-mb)*1000:+5.0f})  max {max(res[q]['head'])*1000:5.0f}  context-block identical={same}  {q}")
allb = [x for q in queries for x in res[q]["base"]]; allh = [x for q in queries for x in res[q]["head"]]
print(f"ALL median {statistics.median(allb)*1000:.0f} -> {statistics.median(allh)*1000:.0f} ms; timeouts {timeouts}")
