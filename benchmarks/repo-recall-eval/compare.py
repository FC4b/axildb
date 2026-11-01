#!/usr/bin/env python3
"""Score base vs head recall runs against the labels in queries.json.
Usage: compare.py CORPUS_DIR QUERIES BASE.json HEAD.json"""
import json, math, re, sys

corpus_dir, qpath, base_p, head_p = sys.argv[1:5]
keys = json.load(open(f"{corpus_dir}/keys.json"))
id2key = {v: k for k, v in keys.items()}
meta = {}
for line in open(f"{corpus_dir}/corpus.jsonl"):
    r = json.loads(line)
    if r.get("kind") == "record":
        meta[r["id"]] = dict(table=r["table"], date=r["created_at"][:10], subject=r["data"].get("subject") or r["data"].get("summary"))
queries = {q["id"]: q for q in json.load(open(qpath))["queries"]}

def relevant(q):
    if "keys" in q:
        rel = {keys[k] for k in q["keys"] if k in keys}
        missing = [k for k in q["keys"] if k not in keys]
        if missing:
            print("  label key missing:", missing)
        return rel
    rule = q["rule"]
    rx = re.compile(rule["re"], re.I)
    return {rid for rid, m in meta.items() if m["table"] == "commits" and rule["from"] <= m["date"] <= rule["to"] and rx.search(m["subject"] or "")}

def ndcg(ids, rel, k=5):
    dcg = sum(1 / math.log2(i + 2) for i, x in enumerate(ids[:k]) if x in rel)
    ideal = sum(1 / math.log2(i + 2) for i in range(min(k, len(rel))))
    return dcg / ideal if ideal else 0.0

base = {r["id"]: r for r in json.load(open(base_p))}
head = {r["id"]: r for r in json.load(open(head_p))}
agg = {"base": [], "head": []}
by_kind = {}
print(f"{'qid':4} {'kind':5} {'|rel|':>5} {'hit5 b/h':>8} {'ndcg5 b/h':>13} {'p5 b/h':>9}  joined(head) changes")
for qid, q in queries.items():
    rel = relevant(q)
    b = [h["id"] for h in base[qid]["hits"]][:5]
    h_hits = head[qid]["hits"][:5]
    hd = [h["id"] for h in h_hits]
    mb = (int(any(x in rel for x in b)), ndcg(b, rel), sum(x in rel for x in b) / 5)
    mh = (int(any(x in rel for x in hd)), ndcg(hd, rel), sum(x in rel for x in hd) / 5)
    agg["base"].append(mb); agg["head"].append(mh)
    by_kind.setdefault(q["kind"], {"base": [], "head": []})
    by_kind[q["kind"]]["base"].append(mb); by_kind[q["kind"]]["head"].append(mh)
    joined = [(i, x["joined_via"]) for i, x in enumerate(h_hits) if x["joined_via"]]
    changed = b != hd
    print(f"{qid:4} {q['kind']:5} {len(rel):5} {mb[0]}/{mh[0]:<6} {mb[1]:.3f}/{mh[1]:.3f} {mb[2]:.1f}/{mh[2]:.1f}  {joined} {'CHANGED' if changed else ''}")
    if changed:
        for tag, ids in (("base", b), ("head", hd)):
            for i, x in enumerate(ids):
                m = meta.get(x, {})
                jv = next((hh["joined_via"] for hh in h_hits if hh["id"] == x), None) if tag == "head" else None
                print(f"      {tag} {i+1} {'R' if x in rel else '.'} {m.get('table','?'):7} {m.get('date','?')} {(jv or ''):6} {(m.get('subject') or '')[:80]}")
        displaced = [x for x in b if x in rel and x not in hd]
        if displaced:
            print("      DISPLACED relevant:", [id2key.get(x) for x in displaced])
def mean(rows, i):
    return sum(r[i] for r in rows) / len(rows) if rows else 0
for name, rows in (("ALL", agg),) + tuple(by_kind.items()):
    print(f"{name:6} n={len(rows['base'])} hit@5 {mean(rows['base'],0):.3f} -> {mean(rows['head'],0):.3f}  "
          f"ndcg@5 {mean(rows['base'],1):.4f} -> {mean(rows['head'],1):.4f}  p@5 {mean(rows['base'],2):.3f} -> {mean(rows['head'],2):.3f}")
for tag, runs in (("base", base), ("head", head)):
    walls = sorted(r["wall_s"] for r in runs.values())
    print(f"wall {tag}: median {walls[len(walls)//2]:.3f}s p90 {walls[int(len(walls)*0.9)]:.3f}s max {walls[-1]:.3f}s")
