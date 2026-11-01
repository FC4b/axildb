#!/usr/bin/env python3
"""Post-hoc probes (not the labelled set): top-5 base vs head for given queries.
Usage: probe_top5.py BASE_BIN BASE_DB HEAD_BIN HEAD_DB CORPUS query..."""
import json, subprocess, sys
bb, bdb, hb, hdb, cdir = sys.argv[1:6]
meta = {}
for line in open(f"{cdir}/corpus.jsonl"):
    r = json.loads(line)
    if r.get("kind") == "record":
        meta[r["id"]] = (r["created_at"][:10], (r["data"].get("subject") or r["data"].get("summary"))[:60])
def run(b, db, q):
    p = subprocess.run([b, "--db", db, "recall", q, "--top-k", "5", "--explain", "--recall-format", "full"], capture_output=True, text=True)
    return json.loads(p.stdout) if p.stdout.strip() else []
for q in sys.argv[6:]:
    b = run(bb, bdb, q); h = run(hb, hdb, q)
    same = [r["id"] for r in b][:5] == [r["id"] for r in h][:5]
    print("==", q, "SAME" if same else "CHANGED")
    if not same:
        for tag, rows in (("base", b), ("head", h)):
            for i, r in enumerate(rows[:5]):
                ex = r.get("explanation") or {}
                sig = {k: round(v, 2) for s in ex.get("signals", []) for k, v in s.items() if k in ("vector_similarity", "keyword_match", "qtc_best_chunk")}
                print(f"  {tag} {i+1} {r['score']:.3f} {(ex.get('joined_via') or ''):6} {meta.get(r['id'], ('?','?'))} {sig}")
