#!/usr/bin/env python3
"""Run each query at --top-k K on base and head (no widen, no dedup change),
report how many joined records head holds per depth and the first rank where
the two lists differ. Usage: deep.py BASE_BIN BASE_DB HEAD_BIN HEAD_DB QUERIES K"""
import json, subprocess, sys
bb, bdb, hb, hdb, qp, k = sys.argv[1:7]
k = int(k)
def run(b, db, q):
    p = subprocess.run([b, "--db", db, "recall", q, "--top-k", str(k), "--explain", "--recall-format", "full", "--no-widen"], capture_output=True, text=True)
    rows = json.loads(p.stdout) if p.stdout.strip() else []
    return [(r["id"], (r.get("explanation") or {}).get("joined_via"), r.get("score")) for r in rows]
tot = {"graph": 0, "window": 0}
for q in json.load(open(qp))["queries"]:
    b = run(bb, bdb, q["q"]); h = run(hb, hdb, q["q"])
    bi = [x[0] for x in b]; hi = [x[0] for x in h]
    first_diff = next((i for i, (x, y) in enumerate(zip(bi, hi)) if x != y), None)
    joined = [(i + 1, via) for i, (_, via, _) in enumerate(h) if via]
    for _, via in joined:
        tot[via] += 1
    print(q["id"], "len", len(bi), len(hi), "first_diff_rank", None if first_diff is None else first_diff + 1,
          "joined(rank,via)", joined[:12], "top10 same set", set(bi[:10]) == set(hi[:10]))
print("joined totals in top", k, tot)
