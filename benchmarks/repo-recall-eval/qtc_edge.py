#!/usr/bin/env python3
"""The query-time chunk window's edge in one build's top K (--no-widen): the
records the window rescored (signal qtc_best_chunk) and the rest, blended on
their stored vector (qtc_stored_vector) on builds that do and unblended on
builds that do not. Per query: how far the window's blend lifted its records
(final minus pre-blend score, pre-blend = (final - a * best) / (1 - a),
a = 0.7), the gap at the edge, and how many records outside the window rank
above the lowest one inside; where the rest are unblended, how many of them
would, blended on their stored vector.
Usage: qtc_edge.py BIN DB QUERIES K"""
import json, statistics, subprocess, sys

b, db, qp, k = sys.argv[1:5]
A = 0.7
lifts, would, passed, queries = [], 0, 0, 0
for q in json.load(open(qp))["queries"]:
    p = subprocess.run([b, "--db", db, "recall", q["q"], "--top-k", k, "--explain",
                        "--recall-format", "full", "--no-widen"], capture_output=True, text=True)
    rows = json.loads(p.stdout) if p.stdout.strip() else []
    inside, outside = [], []
    for rank, r in enumerate(rows, 1):
        sig = {n: v for s in (r.get("explanation") or {}).get("signals", []) for n, v in s.items()}
        if "qtc_best_chunk" in sig:
            inside.append((rank, r["score"], (r["score"] - A * sig["qtc_best_chunk"]) / (1 - A)))
        else:
            outside.append((rank, r["score"], "qtc_stored_vector" in sig, sig.get("vector_similarity", 0.0)))
    if not inside or not outside:
        continue
    queries += 1
    low_rank, low = max((rank, s) for rank, s, _ in inside)
    lifts += [s - pre for _, s, pre in inside]
    above = sum(1 for rank, _, _, _ in outside if rank < low_rank)
    passed += above
    unblended = [o for o in outside if not o[2]]
    w = sum(1 for _, s, _, v in unblended if A * v + (1 - A) * s > low)
    would += w
    top_out = max(s for _, s, _, _ in outside)
    print(f"{q['id']}: window {len(inside)} (lowest at #{low_rank}, {low:.3f}); best outside {top_out:.3f}; "
          f"outside ranked above it {above}; unblended that would pass it if blended {w}")
print(f"all ({queries} queries): window lift median {statistics.median(lifts):+.3f} "
      f"(min {min(lifts):+.3f}, max {max(lifts):+.3f}); records outside the window ranked above its "
      f"lowest record: {passed}; unblended that would be, if blended: {would}")
