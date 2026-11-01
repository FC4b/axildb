#!/usr/bin/env python3
"""For each query, the cosine distribution of every stored record under `axil search`.
Usage: cosdist.py BIN DB QUERIES"""
import json, subprocess, sys
b, db, qp = sys.argv[1:4]
allmin = 1.0; n_le0 = 0; meds = []
for q in json.load(open(qp))["queries"]:
    p = subprocess.run([b, "--db", db, "search", q["q"], "--top-k", "5000"], capture_output=True, text=True)
    rows = json.loads(p.stdout)
    s = sorted(float(r["score"]) for r in rows)
    allmin = min(allmin, s[0]); n_le0 += sum(1 for x in s if x <= 0); meds.append(s[len(s)//2])
    print(q["id"], len(s), "min %.3f p10 %.3f med %.3f p90 %.3f max %.3f" % (s[0], s[len(s)//10], s[len(s)//2], s[int(len(s)*.9)], s[-1]))
print("global min", allmin, "records <= 0 over all queries:", n_le0, "median of medians", sorted(meds)[len(meds)//2])
