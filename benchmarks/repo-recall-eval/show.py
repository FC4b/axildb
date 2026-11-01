#!/usr/bin/env python3
"""Show base and head lists for one query with signals. Usage: show.py BASE_BIN BASE_DB HEAD_BIN HEAD_DB CORPUS K QUERY [extra args]"""
import json, subprocess, sys
bb, bdb, hb, hdb, cdir, k, q = sys.argv[1:8]
extra = sys.argv[8:]
meta = {}
for line in open(f"{cdir}/corpus.jsonl"):
    r = json.loads(line)
    if r.get("kind") == "record":
        meta[r["id"]] = (r["table"], r["created_at"][:10], (r["data"].get("subject") or r["data"].get("summary"))[:70])
for tag, b, db in (("BASE", bb, bdb), ("HEAD", hb, hdb)):
    p = subprocess.run([b, "--db", db, "recall", q, "--top-k", k, "--explain", "--recall-format", "full", *extra], capture_output=True, text=True)
    rows = json.loads(p.stdout) if p.stdout.strip() else []
    print(tag, len(rows))
    for i, r in enumerate(rows):
        ex = r.get("explanation") or {}
        sig = {kk: round(v, 3) for s in ex.get("signals", []) for kk, v in s.items()}
        m = meta.get(r["id"], ("?", "?", "?"))
        print(f" {i+1:2} {r['score']:.4f} {m[0]:7} {m[1]} {(ex.get('joined_via') or ''):6} {m[2]:70} {sig}")
