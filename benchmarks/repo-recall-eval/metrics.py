#!/usr/bin/env python3
"""Recall@k and NDCG@k (k = 5, 10, 20) of one build against the labels in
queries.json, each k a recall of its own (`--top-k k`, CLI defaults
otherwise, so dedup and widening act as they do for that k); per query and
per kind of query (plain, span, point), with each query's top-5 ids. Writes
JSON to OUT.
Usage: metrics.py BIN DB QUERIES CORPUS OUT"""
import json, math, re, subprocess, sys

b, db, qp, cdir, out = sys.argv[1:6]
keys = json.load(open(f"{cdir}/keys.json"))
meta = {}
for line in open(f"{cdir}/corpus.jsonl"):
    r = json.loads(line)
    if r.get("kind") == "record":
        meta[r["id"]] = dict(table=r["table"], date=r["created_at"][:10],
                             subject=r["data"].get("subject") or r["data"].get("summary"))


def relevant(q):
    if "keys" in q:
        return {keys[k] for k in q["keys"] if k in keys}
    rule = q["rule"]
    rx = re.compile(rule["re"], re.I)
    return {rid for rid, m in meta.items()
            if m["table"] == "commits" and rule["from"] <= m["date"] <= rule["to"]
            and rx.search(m["subject"] or "")}


def ndcg(ids, rel, k):
    dcg = sum(1 / math.log2(i + 2) for i, x in enumerate(ids[:k]) if x in rel)
    ideal = sum(1 / math.log2(i + 2) for i in range(min(k, len(rel))))
    return dcg / ideal if ideal else 0.0


res = {"per_query": {}, "top5": {}, "by_k": {}, "by_kind": {}}
rows = {}
for q in json.load(open(qp))["queries"]:
    rel = relevant(q)
    for k in (5, 10, 20):
        p = subprocess.run([b, "--db", db, "recall", q["q"], "--top-k", str(k),
                            "--explain", "--recall-format", "full"],
                           capture_output=True, text=True)
        if p.returncode != 0:
            sys.exit(f"{q['id']}@{k}: exit {p.returncode}: {p.stderr.strip()[:300]}")
        ids = [r["id"] for r in (json.loads(p.stdout) if p.stdout.strip() else [])][:k]
        rec = sum(x in rel for x in ids) / min(k, len(rel)) if rel else 0.0
        nd = ndcg(ids, rel, k)
        rows.setdefault(k, []).append((q.get("kind", "?"), rec, nd))
        res["per_query"][f"{q['id']}@{k}"] = {"recall": round(rec, 4), "ndcg": round(nd, 4)}
        if k == 5:
            res["top5"][q["id"]] = ids
for k, rs in rows.items():
    res["by_k"][str(k)] = {
        "recall": round(sum(r for _, r, _ in rs) / len(rs), 4),
        "ndcg": round(sum(n for _, _, n in rs) / len(rs), 4),
        "queries": len(rs),
    }
    groups = {}
    for kind, r, n in rs:
        groups.setdefault(kind, []).append((r, n))
    res["by_kind"][str(k)] = {
        g: {"recall": round(sum(r for r, _ in v) / len(v), 4),
            "ndcg": round(sum(n for _, n in v) / len(v), 4), "queries": len(v)}
        for g, v in sorted(groups.items())
    }
json.dump(res, open(out, "w"), indent=1)
for k in ("5", "10", "20"):
    print(f"k={k:>2} recall {res['by_k'][k]['recall']:.4f} ndcg {res['by_k'][k]['ndcg']:.4f}")
