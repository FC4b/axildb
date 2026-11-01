#!/usr/bin/env python3
"""Inversions caused by scoring joined records on their stored cosine while
FTS-only search hits get vector_similarity 0: in head's top-K, a joined record
ranked above an FTS-only hit whose true cosine (axil search, per-record best)
is >= the joined record's and whose keyword_match is >= the joined record's.
No evidence that a build has none: it sees only the full-text-only hits still
in the list, and a5e39c5, which scored those hits 0, pushed all 209 of them
out of its top 80 (ftsonly.py counts that), so it finds none there
either. Use ftsonly.py.
Usage: asym.py HEAD_BIN HEAD_DB PROBE_DB QUERIES K"""
import json, re, subprocess, sys
hb, hdb, pdb, qp, k = sys.argv[1:6]
from_temporal = re.compile(r"\b(in|during)\s+(january|february|march|april|may|june|july|august|september|october|november|december)\b|\bsince \S+|\bbefore \S+|\bbetween \S+ and \S+|\bin the past month\b|\blast month\b", re.I)
def fts_only(r, s):
    # A full-text hit vector search did not return: named by found_by where
    # the build reports it, else a search hit with vector similarity 0 (on
    # builds that scored such hits 0).
    ex = r.get("explanation") or {}
    if "found_by" in ex:
        return ex["found_by"] == ["fts"]
    return not ex.get("joined_via") and s.get("vector_similarity", 0) <= 0
tot_inv = 0; tot_q = 0
for q in json.load(open(qp))["queries"]:
    p = subprocess.run([hb, "--db", hdb, "recall", q["q"], "--top-k", k, "--explain", "--recall-format", "full"], capture_output=True, text=True)
    rows = json.loads(p.stdout) if p.stdout.strip() else []
    cleaned = from_temporal.sub("", q["q"]).strip()
    s = subprocess.run([hb, "--db", pdb, "search", cleaned, "--top-k", "5000"], capture_output=True, text=True)
    cos = {r["id"]: float(r["score"]) for r in json.loads(s.stdout)}
    sig = lambda r: {kk: v for x in (r.get("explanation") or {}).get("signals", []) for kk, v in x.items()}
    inv = []
    for i, j in enumerate(rows):
        if i >= 20:
            break
        if not (j.get("explanation") or {}).get("joined_via"):
            continue
        sj = sig(j)
        for t in rows[i + 1:]:
            st = sig(t)
            if not fts_only(t, st):
                continue
            if cos.get(t["id"], 0) >= cos.get(j["id"], 0) and st.get("keyword_match", 0) >= sj.get("keyword_match", 0):
                inv.append(((j.get("data") or {}).get("summary", "")[:50], round(cos.get(j["id"], 0), 3), (t.get("data") or {}).get("summary", "")[:50], round(cos.get(t["id"], 0), 3)))
    tot_inv += len(inv); tot_q += bool(inv)
    print(q["id"], "inversions", len(inv), inv[:2])
print("queries with an inversion:", tot_q, "total inversions:", tot_inv)
