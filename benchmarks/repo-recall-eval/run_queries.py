#!/usr/bin/env python3
"""Run every query of queries.json through `<bin> recall` on <db>, top-5,
--explain, and write the results (ids, tables, scores, signals, joined_via,
wall time). Usage: run_queries.py BIN DB QUERIES OUT [extra recall args...]"""
import json, subprocess, sys, time

bin_, db, qpath, out = sys.argv[1:5]
extra = sys.argv[5:]
queries = json.load(open(qpath))["queries"]
results = []
for q in queries:
    cmd = [bin_, "--db", db, "recall", q["q"], "--top-k", "5", "--explain", "--recall-format", "full", *extra]
    t0 = time.perf_counter()
    p = subprocess.run(cmd, capture_output=True, text=True)
    wall = time.perf_counter() - t0
    try:
        rows = json.loads(p.stdout) if p.stdout.strip() else []
    except json.JSONDecodeError:
        rows = []
    if isinstance(rows, dict):
        rows = rows.get("results", [])
    hits = []
    for r in rows:
        ex = r.get("explanation") or {}
        hits.append(dict(id=r.get("id"), table=r.get("table"), score=r.get("score"),
                         summary=(r.get("data") or {}).get("summary", "")[:90],
                         created_at=r.get("created_at"),
                         joined_via=ex.get("joined_via"),
                         signals={k: v for s in ex.get("signals", []) for k, v in s.items()}))
    results.append(dict(id=q["id"], q=q["q"], wall_s=round(wall, 3), rc=p.returncode,
                        stderr=p.stderr[-600:], hits=hits))
    print(q["id"], f"{wall:.2f}s", len(hits), "joined:", sum(1 for h in hits if h["joined_via"]), file=sys.stderr)
json.dump(results, open(out, "w"), indent=1)
