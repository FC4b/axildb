#!/usr/bin/env python3
"""FTS-only hits (vector_similarity 0 in base) in base's list: their rank in base
and in head (top-80), with their true cosine, and how many joined records head
ranks above them with a lower true cosine. Labels from queries.json mark relevance.
Usage: ftsonly.py BASE_BIN BASE_DB HEAD_BIN HEAD_DB PROBE_DB QUERIES CORPUS"""
import json, re, subprocess, sys
bb, bdb, hb, hdb, pdb, qp, cdir = sys.argv[1:8]
keys = json.load(open(f"{cdir}/keys.json"))
meta = {}
for line in open(f"{cdir}/corpus.jsonl"):
    r = json.loads(line)
    if r.get("kind") == "record":
        meta[r["id"]] = dict(table=r["table"], date=r["created_at"][:10], subject=r["data"].get("subject") or r["data"].get("summary"))
def relevant(q):
    if "keys" in q:
        return {keys[k] for k in q["keys"] if k in keys}
    rule = q["rule"]; rx = re.compile(rule["re"], re.I)
    return {rid for rid, m in meta.items() if m["table"] == "commits" and rule["from"] <= m["date"] <= rule["to"] and rx.search(m["subject"] or "")}
TEMP = re.compile(r"\b(in|during)\s+(january|february|march|april|may|june|july|august|september|october|november|december)\b|\bsince \S+|\bbefore \S+|\bbetween \S+ and \S+|\bin the past month\b|\blast month\b", re.I)
def run(b, db, q):
    p = subprocess.run([b, "--db", db, "recall", q, "--top-k", "80", "--explain", "--recall-format", "full", "--no-widen"], capture_output=True, text=True)
    return json.loads(p.stdout) if p.stdout.strip() else []
sig = lambda r: {kk: v for x in (r.get("explanation") or {}).get("signals", []) for kk, v in x.items()}
summary = dict(fts_only=0, fts_only_rel=0, fts_only_rel_top10_base=0, fts_only_rel_top10_head=0, gone=0, gone_rel=0)
for q in json.load(open(qp))["queries"]:
    rel = relevant(q)
    b = run(bb, bdb, q["q"]); h = run(hb, hdb, q["q"])
    hrank = {r["id"]: i + 1 for i, r in enumerate(h)}
    s = subprocess.run([hb, "--db", pdb, "search", TEMP.sub("", q["q"]).strip(), "--top-k", "5000"], capture_output=True, text=True)
    cos = {r["id"]: float(r["score"]) for r in json.loads(s.stdout)}
    lines = []
    for i, r in enumerate(b):
        if sig(r).get("vector_similarity", 0) > 0:
            continue
        summary["fts_only"] += 1
        isrel = r["id"] in rel
        summary["fts_only_rel"] += isrel
        hr = hrank.get(r["id"])
        if hr is None:
            summary["gone"] += 1; summary["gone_rel"] += isrel
        if isrel and i < 10: summary["fts_only_rel_top10_base"] += 1
        if isrel and hr is not None and hr <= 10: summary["fts_only_rel_top10_head"] += 1
        above = [x for x in h[: (hr - 1) if hr else len(h)] if (x.get("explanation") or {}).get("joined_via") and cos.get(x["id"], 0) <= cos.get(r["id"], 0)]
        lines.append(f"   base#{i+1:2} head#{hr if hr else '>80':>3} {'R' if isrel else '.'} cos {cos.get(r['id'],0):.3f} kw {sig(r).get('keyword_match',0):.2f} weaker-joined-above {len(above):2} {(meta.get(r['id'],{}).get('subject') or '')[:60]}")
    if lines:
        print(q["id"], q["q"]); print("\n".join(lines[:8]))
print(summary)
