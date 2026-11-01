#!/usr/bin/env python3
"""Depth metrics: run base/head at --top-k 20 (CLI defaults otherwise) and score
recall@k / ndcg@k for k in 5,10,20 against the labels; list joined records in
head's top 10 with relevance. Usage: deep_metrics.py BASE_BIN BASE_DB HEAD_BIN HEAD_DB QUERIES CORPUS OUT"""
import json, math, re, subprocess, sys
bb, bdb, hb, hdb, qp, cdir, out = sys.argv[1:8]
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
def run(b, db, q, k):
    p = subprocess.run([b, "--db", db, "recall", q, "--top-k", str(k), "--explain", "--recall-format", "full"], capture_output=True, text=True)
    rows = json.loads(p.stdout) if p.stdout.strip() else []
    return [(r["id"], (r.get("explanation") or {}).get("joined_via")) for r in rows][:k]
def ndcg(ids, rel, k):
    dcg = sum(1 / math.log2(i + 2) for i, x in enumerate(ids[:k]) if x in rel)
    ideal = sum(1 / math.log2(i + 2) for i in range(min(k, len(rel))))
    return dcg / ideal if ideal else 0.0
rows = []
for q in json.load(open(qp))["queries"]:
    rel = relevant(q)
    for k in (5, 10, 20):
        b = [x[0] for x in run(bb, bdb, q["q"], k)]
        h_full = run(hb, hdb, q["q"], k); h = [x[0] for x in h_full]
        rows.append(dict(qid=q["id"], kind=q["kind"], k=k, nrel=len(rel), base_len=len(b), head_len=len(h),
                         b_rec=sum(x in rel for x in b) / min(k, len(rel)), h_rec=sum(x in rel for x in h) / min(k, len(rel)),
                         b_ndcg=ndcg(b, rel, k), h_ndcg=ndcg(h, rel, k),
                         joined=[(i + 1, via, x in rel, meta.get(x, {}).get("date"), (meta.get(x, {}).get("subject") or "")[:70]) for i, (x, via) in enumerate(h_full) if via],
                         displaced=[(meta.get(x, {}).get("subject") or "")[:70] for x in b if x in rel and x not in h]))
json.dump(rows, open(out, "w"), indent=1)
for k in (5, 10, 20):
    for kind in ("plain", "span", "point", None):
        sel = [r for r in rows if r["k"] == k and (kind is None or r["kind"] == kind)]
        if not sel: continue
        m = lambda f: sum(r[f] for r in sel) / len(sel)
        print(f"k={k:2} {kind or 'ALL':5} n={len(sel):2} recall {m('b_rec'):.4f} -> {m('h_rec'):.4f}  ndcg {m('b_ndcg'):.4f} -> {m('h_ndcg'):.4f}")
for r in rows:
    if r["k"] in (10, 20) and (r["b_ndcg"] != r["h_ndcg"] or r["displaced"] or r["base_len"] != r["head_len"]):
        print(f"{r['qid']} k={r['k']} len {r['base_len']}->{r['head_len']} ndcg {r['b_ndcg']:.3f}->{r['h_ndcg']:.3f} rec {r['b_rec']:.2f}->{r['h_rec']:.2f} joined_rel={sum(1 for j in r['joined'] if j[2])}/{len(r['joined'])} displaced={r['displaced']}")
